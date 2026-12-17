# Codex Hook Capture

| ID    | Owner  | Status |
| ----- | ------ | ------ |
| CODEX | @aneki | Draft  |

**Last reviewed:** 2026-12-17. All items are `Draft`. Shaped from the
[multi-agent hook capture spec](../specs/2026-11-15-multi-agent-hook-capture-design.md)
after council design session `plan-c44bc986` (REPLAN, amendments applied).
D-012 approves the integration surface; no target release is set.

## Purpose

Capture OpenAI Codex sessions with the same fidelity as Claude Code, so memory
captured under either agent is injected into the other in the same project.
This module also carries the thin foundation every later agent reuses: byte
goldens for today's Claude Code hook output, the `--agent` selector, the
`scopeIds.agentId` tag and a `kindling search --agent` filter.

**Exit criterion:** in a fresh project with only the `kindling` binary
installed, `kindling init --codex` and one Codex session leave its tool calls
in `kindling search --agent codex`, and a Claude Code SessionStart in the same
project injects that Codex context (and the reverse).

## In Scope

- Byte-exact goldens for the Claude Code SessionStart reply and `map_capture`
  output, before any refactor.
- `kindling hook --agent <name>` in both entry modes, defaulting to `claude`.
- `scopeIds.agentId` on hook observations and session capsules; Claude Code
  starts carrying `agentId: "claude"`.
- `kindling search --agent <name>`.
- Codex fixtures from a real run; `apply_patch` mapping; failure detection in
  PostToolUse.
- `kindling init --codex` and `--uninstall`, user scope, `hooks.json` only.
- `CONTEXT.md` `agentId` contract and the Codex integration docs.

## Out of Scope

- Payload-based agent detection, `agentHint` and the double-capture test
  (module 16, Grok Build).
- A shared installer framework; shared code is extracted when module 16 adds
  the second installer.
- Recording `apply_patch` bodies or richer diff content (council amendment 6).
- Codex plugins (`.codex-plugin`) and Codex `config.toml` edits.
- Backfilling `agentId` on history captured before CODEX-003.
- Tagging anvil sessions (requested in the anvil repository).
- Origin labels and data-not-instructions framing for injected context
  (council amendment 15; later work).

## Interfaces

**Depends on:** the shipped hook pipeline (`crates/kindling/src/hook/`), the
#372 tool-event id key, SessionEnd capsule close (#334) and SessionStart
compaction context (#359, #378).

**Exposes:** the `--agent` hook selector, `run_hook_with_agent` (new public
function; `run_hook` unchanged), `kindling search --agent`,
`kindling init --codex [--uninstall] [--bin <path>]`, and the closed
`agentId` value list documented in `CONTEXT.md`.

**Constraints:** the spec's [Invariants](../specs/2026-11-15-multi-agent-hook-capture-design.md#invariants)
bind every item.

## Ready Checklist

- [x] Spec reconciled with `main` and amended after council design
- [x] Discuss-first approval of the integration surface recorded (D-012)
- [ ] Target release named
- [ ] CODEX-001 goldens on `main` before any hook refactor is promoted
- [ ] Codex findings verified against official docs and a real run (CODEX-005)

## Work Items

### CODEX-001: Pin today's Claude Code hook output byte for byte

- **Status:** Draft
- **Spec:** Council amendment 4; Validation (Injection)
- **Intent:** Any later hook change that alters Claude Code output is caught,
  because `parity.rs` covers the export bundle and nothing pins the hook
  envelope's bytes.
- **Expected Outcome:** Golden tests hold the exact bytes of the Claude Code
  SessionStart reply (each `source`) and of `map_capture` output for the
  existing capture cases. No behaviour change.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test hook_golden`
- **Dependencies:** none
- **Files:** `crates/kindling/tests/hook_golden.rs`, `crates/kindling/tests/fixtures/`
- **Confidence:** high

### CODEX-002: Select the agent with `kindling hook --agent`

- **Status:** Draft
- **Spec:** Hook entry point; council amendments 3 and 8
- **Intent:** A hook invocation can say which agent runs it without breaking
  existing plugin installs or the public hook API.
- **Expected Outcome:** `kindling hook [--agent claude|codex] <type>` and the
  `kindling-hook` entry mode both parse the flag; it defaults to `claude`; an
  unknown agent logs one stderr line and exits 0. `run_hook` keeps its
  signature and `run_hook_with_agent` is added. CODEX-001 goldens unchanged.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test cli hook_agent_flag`
- **Dependencies:** CODEX-001
- **Files:** `crates/kindling/src/main.rs`, `crates/kindling/src/hook/mod.rs`
- **Confidence:** high

### CODEX-003: Tag hook observations and session capsules with `agentId`

- **Status:** Draft
- **Spec:** Decision; Sequencing 1; council amendments 4 and 7
- **Intent:** Memory from different agents in one project stays
  distinguishable, including the summary tier.
- **Expected Outcome:** Hook observations and the session capsule carry
  `scopeIds.agentId` from the selected agent, set in the dispatch layer next
  to `in_project`. Claude Code captures carry `agentId: "claude"`; every other
  byte of the CODEX-001 goldens is unchanged; `capture-cases.json` is not
  edited. SessionStart injection does not filter by `agentId`.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test hook_golden agent_id`
- **Dependencies:** CODEX-002
- **Files:** `crates/kindling/src/hook/mapping.rs`, `crates/kindling/src/hook/mod.rs`
- **Confidence:** high

### CODEX-004: Filter `kindling search` by agent

- **Status:** Draft
- **Spec:** Validation (End to end); council amendment 12; D-012
- **Intent:** Users, and this module's exit check, can see what one agent
  captured.
- **Expected Outcome:** `kindling search --agent <name>` returns only
  observations whose `scopeIds.agentId` matches, through the provider's
  existing `agent_id` filter; omitting the flag changes nothing.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test cli search_agent_filter`
- **Dependencies:** CODEX-003
- **Files:** `crates/kindling/src/cli.rs`, `crates/kindling/src/commands/`
- **Confidence:** high

### CODEX-005: Verify Codex findings and record real-run fixtures

- **Status:** Draft
- **Spec:** Findings (Codex); Open question 7; council amendment 11
- **Intent:** Codex support is built on what a pinned Codex release actually
  sends, not on the 2026-11-14/15 source reading alone.
- **Expected Outcome:** Fixtures recorded from a real Codex run (version
  pinned) for SessionStart, PostToolUse (`Bash`, `apply_patch`, a failing
  command, an MCP tool), UserPromptSubmit, SubagentStop, SessionEnd and
  PreCompact, plus a short findings note: official-docs check, session and
  tool-use ids unique and free of `:`, how Codex reads PreCompact output, and
  that the hook config needs no extra `tag` key.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test capture_codex fixtures_parse`
- **Dependencies:** none
- **Files:** `crates/kindling/tests/fixtures/codex/`
- **Confidence:** medium

### CODEX-006: Map Codex `apply_patch` to a path-only `file_diff`

- **Status:** Draft
- **Spec:** Findings (Codex, kindling needs); Tool-name tables; council
  amendments 5 and 6
- **Intent:** Codex edits are captured as file changes without storing file
  contents.
- **Expected Outcome:** A Codex `apply_patch` event becomes a `file_diff`
  observation listing the file paths from the patch headers and the action;
  the patch body is never stored; `content` uses the canonical name and
  provenance keeps `rawToolName`. MCP tools keep today's unknown-tool
  behaviour.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test capture_codex apply_patch`
- **Dependencies:** CODEX-003, CODEX-005
- **Confidence:** medium

### CODEX-007: Capture failed Codex tool calls as errors

- **Status:** Draft
- **Spec:** Findings (Codex, kindling needs)
- **Intent:** Codex has no PostToolUseFailure event, so failures are found in
  PostToolUse or they are lost.
- **Expected Outcome:** A Codex PostToolUse with a non-zero exit or an error in
  `tool_response` is captured as an `error` observation, matching what Claude
  Code's PostToolUseFailure produces.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test capture_codex failure`
- **Dependencies:** CODEX-003, CODEX-005
- **Confidence:** medium

### CODEX-008: Inject context into Codex sessions

- **Status:** Draft
- **Spec:** Output formatting; Decision (cross-tool continuity)
- **Intent:** A Codex session starts with the project's memory, including what
  Claude Code captured.
- **Expected Outcome:** `kindling hook --agent codex session-start` returns the
  Claude-shaped envelope Codex reads, with context captured under
  `agentId: "claude"` in the same project; SessionEnd closes the Codex session
  capsule. kindling registers `pre-compact` for Codex only if CODEX-005 shows
  Codex reads it as Claude Code does.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test capture_codex session_start_cross_agent`
- **Dependencies:** CODEX-003, CODEX-005
- **Confidence:** medium

### CODEX-009: Install Codex hooks with `kindling init --codex`

- **Status:** Draft
- **Spec:** Installers and consent; council amendments 8 and 9
- **Intent:** Codex users get capture from the binary alone, through an opt-in
  install that never surprises them.
- **Expected Outcome:** `kindling init --codex` merges kindling's entries into
  user-scope `~/.codex/hooks.json` (never `config.toml`); keeps entries it
  doesn't own; refuses an unparseable file; writes atomically, keeps the file
  mode and follows a declared symlink policy; writes a vetted absolute binary
  path or refuses and asks for `--bin`; prints what it wrote and where and the
  Codex trust-review notice; self-tests the written hook; a re-run leaves the
  file byte-identical.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test init_codex install`
- **Dependencies:** CODEX-002, CODEX-005
- **Files:** `crates/kindling/src/commands/init.rs`, `crates/kindling/src/cli.rs`
- **Confidence:** medium

### CODEX-010: Remove Codex hooks with `kindling init --codex --uninstall`

- **Status:** Draft
- **Spec:** Installers and consent; Validation (Uninstall); council amendment 9
- **Intent:** Users can take kindling out of Codex as cleanly as they put it in.
- **Expected Outcome:** `--uninstall` removes only entries that still match what
  kindling wrote, warns about and keeps edited ones, and leaves a file that
  matches its pre-install state when nothing else changed.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test init_codex uninstall`
- **Dependencies:** CODEX-009
- **Confidence:** high

### CODEX-011: Document the `agentId` contract

- **Status:** Draft
- **Spec:** Decision; Sequencing 6; council amendment 13
- **Intent:** Integrations, including anvil, can rely on one meaning of
  `agentId` before they adopt it.
- **Expected Outcome:** `CONTEXT.md` defines the agent term, the closed
  `scopeIds.agentId` list (`claude`, `codex`, `grok`, `antigravity`), the
  difference from `provenance.agentId` (a subagent's id), and the no-backfill
  caveat. `docs/architecture.md` describes the hook entry point with
  `--agent`, and `docs/development.md` gains an "add an agent" recipe.
- **Validation:** not yet runnable: `pnpm exec oxfmt --check CONTEXT.md docs/architecture.md docs/development.md`
- **Dependencies:** CODEX-003
- **Confidence:** high

### CODEX-012: Document Codex capture for users

- **Status:** Draft
- **Spec:** Installers and consent (docs); Risks (built-in memory); Sequencing 6
- **Intent:** Codex users know exactly what kindling records and how it
  relates to Codex's own memories before they install it.
- **Expected Outcome:** `docs/integrations.md` has a Codex section: install and
  uninstall steps, the trust prompt, what is recorded (prompts, tool calls,
  errors; file paths, not file contents; secrets masked; data local), how it
  complements Codex's built-in memories, and the `agentId` history caveat.
- **Validation:** not yet runnable: `pnpm exec oxfmt --check docs/integrations.md`
- **Dependencies:** CODEX-009, CODEX-011
- **Confidence:** high

### CODEX-013: Record the Codex end-to-end acceptance receipt

- **Status:** Draft
- **Spec:** Validation (End to end, Cross-agent injection); module exit
- **Intent:** Prove the user outcome on a real machine, not only in tests.
- **Expected Outcome:** A dated receipt in this module: fresh project, binary
  only, `kindling init --codex`, one Codex session, then
  `kindling search --agent codex` lists its tool calls, a Claude Code
  SessionStart in the same project injects that context, and a Codex
  SessionStart injects Claude Code context.
- **Validation:** receipt recorded in this module with the Codex and kindling
  versions used
- **Dependencies:** CODEX-004, CODEX-006, CODEX-007, CODEX-008, CODEX-010
- **Confidence:** medium

## Risks

- **Codex hook schema churn.** Codex has renamed hook events before. Fixtures
  pin a Codex version; parsing stays permissive and hooks fail open.
- **Trust re-prompts.** Codex trusts the exact hook definition, so an unstable
  binary path forces re-trust after every upgrade. CODEX-009's path vetting
  and byte-identical re-runs guard this.
- **Silent loss on version skew.** An older binary ignores `--agent` and exits 0. CODEX-009 checks the binary version and self-tests.
