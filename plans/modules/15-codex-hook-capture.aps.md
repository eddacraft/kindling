# Codex Hook Capture

| ID    | Owner  | Status |
| ----- | ------ | ------ |
| CODEX | @aneki | Draft  |

**Last reviewed:** 2026-12-17. All items are `Draft`. Shaped from the
[multi-agent hook capture spec](../specs/2026-11-15-multi-agent-hook-capture-design.md)
after council design sessions `plan-c44bc986` (REPLAN) and `plan-c938154d`
(REPAIR), with their amendments applied. D-012 approves the integration
surface; no target release is set.

## Purpose

Capture OpenAI Codex sessions with the same fidelity as Claude Code, so memory
captured under either agent is injected into the other in the same project.
This module also carries the thin foundation every later agent reuses: goldens
for today's Claude Code hook output, the `--agent` selector, the
`scopeIds.agentId` tag and a `kindling search --agent` filter.

**Exit criterion:** in a fresh project with only the `kindling` binary
installed, `kindling init --codex` and one Codex session leave its tool calls
in `kindling search --agent codex <term> --max 50` (a word from the session's
commands), and a Claude Code SessionStart in the same project injects that
Codex context (and the reverse).

## In Scope

- Goldens for the Claude Code SessionStart reply and the stored hook
  observation, before any refactor.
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
- Codex plugins (`.codex-plugin`), Codex `config.toml` edits and a
  `--project` install mode.
- Backfilling `agentId` on history captured before CODEX-003.
- Tagging anvil sessions (requested in the anvil repository).
- Origin labels and data-not-instructions framing for injected context
  ([#695](https://github.com/eddacraft/kindling/issues/695)).

## Interfaces

**Depends on:** the shipped hook pipeline (`crates/kindling/src/hook/`), the
#372 tool-event id key, SessionEnd capsule close (#334) and SessionStart
compaction context (#359, #378).

**Exposes:** the `--agent` hook selector; new public functions
`run_hook_with_agent` and `dispatch_with_agent` (`run_hook`, `dispatch`,
`map_capture` and `map_capture_in_project` unchanged);
`kindling search --agent`; `kindling init --codex [--uninstall] [--bin <path>]`;
and the closed `agentId` value list documented in `CONTEXT.md`.

**Constraints:** the spec's [Invariants](../specs/2026-11-15-multi-agent-hook-capture-design.md#invariants)
bind every item.

## Ready Checklist

CODEX-001 (tests only) and CODEX-005 (fixtures only) can be promoted without
the gates below. The gates apply to CODEX-002 and later items.

- [x] Spec reconciled with `main` and amended after council design
- [x] Discuss-first approval of the integration surface recorded (D-012)
- [ ] CODEX-001 goldens on `main`
- [ ] Codex findings verified against official docs and a real run (CODEX-005)
- [ ] Target release named (needed before CODEX-009, the installer, ships)

## Work Items

### CODEX-001: Pin today's Claude Code SessionStart reply and stored hook observation

- **Status:** Draft
- **Spec:** Council amendment 4; Validation (Injection)
- **Intent:** Any later hook change that alters Claude Code output is caught.
  `parity.rs` covers the export bundle and `capture_mapping.rs` covers
  `map_capture`, but nothing pins the reply or what dispatch stores.
- **Expected Outcome:** Golden tests hold the Claude Code SessionStart reply
  for each `source` (timestamps and ids normalised) and the stored
  observation's `id` and `scopeIds` after dispatch, through the daemon test
  harness. No behaviour change.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test hook_golden`
- **Dependencies:** none
- **Files:** `crates/kindling/tests/hook_golden.rs`, `crates/kindling/tests/support/`
- **Confidence:** high

### CODEX-002: Select the agent with `kindling hook --agent`

- **Status:** Merged (PR #701, `38732ad`, 2026-12-19)
- **Spec:** Hook entry point; council amendments 3, 8 and 16
- **Intent:** A hook invocation can say which agent runs it without breaking
  existing plugin installs or the public hook API.
- **Expected Outcome:** `kindling hook [--agent claude|codex] <type>` and the
  `kindling-hook` entry mode both parse the flag; it defaults to `claude`; an
  unknown agent logs one stderr line and exits 0. `run_hook` and `dispatch`
  keep their signatures; `run_hook_with_agent` and `dispatch_with_agent` are
  added. CODEX-001 goldens unchanged.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test cli hook_agent_flag`
- **Dependencies:** CODEX-001
- **Files:** `crates/kindling/src/main.rs`, `crates/kindling/src/hook/mod.rs`
- **Confidence:** high

### CODEX-003: Tag hook observations and session capsules with `agentId`

- **Status:** Merged (PR #701, `38732ad`, 2026-12-19)
- **Spec:** Decision; Sequencing 1; council amendments 4 and 7
- **Intent:** Memory from different agents in one project stays
  distinguishable, including the summary tier.
- **Expected Outcome:** Hook observations and the session capsule carry
  `scopeIds.agentId` from the selected agent, set in the private `capture()`
  after `map_capture_in_project` and in the capsule scope `session_start()`
  builds. Claude Code captures
  carry `agentId: "claude"`; the CODEX-001 goldens change only by that field;
  `map_capture` output and `capture-cases.json` are unchanged. SessionStart
  injection does not filter by `agentId`.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test hook_golden agent_id`
- **Dependencies:** CODEX-002
- **Files:** `crates/kindling/src/hook/mod.rs`, `CHANGELOG.md`, `ENGINEERING-HISTORY.md`
- **Confidence:** high

### CODEX-004: Filter `kindling search` by agent

- **Status:** Ready (promoted 2026-12-19, `council-702f37da`)
- **Spec:** Validation (End to end); council amendment 12; D-012
- **Intent:** Users, and this module's exit check, can see what one agent
  captured.
- **Expected Outcome:** `kindling search --agent <name> <query>` returns only
  results whose `scopeIds.agentId` matches, by setting `agent_id` in the
  retrieval scope, which filters pins, the current summary and ranked hits
  alike (council amendment 12); pins and history without an `agentId` are
  not shown under `--agent`; omitting the flag changes nothing.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test cli search_agent_filter`
- **Dependencies:** none
- **Files:** `crates/kindling/src/cli.rs`, `crates/kindling/src/commands/`, `CHANGELOG.md`, `ENGINEERING-HISTORY.md`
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
- **Spec:** Output formatting; Decision (cross-tool continuity); council
  amendment 10
- **Intent:** A Codex session starts with the project's memory, including what
  Claude Code captured.
- **Expected Outcome:** `kindling hook --agent codex session-start` returns the
  Claude-shaped envelope Codex reads, with context captured under
  `agentId: "claude"` in the same project; the golden asserts the reply has no
  decision or permission keys. A Codex SessionEnd closing the session capsule
  is checked in the same test (verification; no new code expected).
  kindling registers `pre-compact` for Codex only if CODEX-005 shows Codex
  reads it as Claude Code does.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test capture_codex session_start_cross_agent`
- **Dependencies:** CODEX-003, CODEX-005
- **Confidence:** medium

### CODEX-009: Install Codex hooks with `kindling init --codex`

- **Status:** Draft
- **Spec:** Installers and consent; council amendments 8, 9, 10 and 16
- **Intent:** Codex users get capture from the binary alone, through an opt-in
  install that never surprises them.
- **Expected Outcome:** `kindling init --codex` merges kindling's entries into
  user-scope `~/.codex/hooks.json` (never `config.toml`), registering only
  SessionStart, PostToolUse, UserPromptSubmit, SubagentStop and SessionEnd
  (plus PreCompact if CODEX-005 allows it), never PreToolUse or
  PermissionRequest. It keeps entries it doesn't own; refuses an unparseable
  file; writes atomically, keeps the file mode and applies amendment 9's
  symlink rule; writes a vetted absolute binary path or refuses and asks for
  `--bin`; runs `<bin> --version` and refuses a binary without `--agent`;
  prints what it wrote and where and the Codex trust-review notice. A re-run
  leaves the file byte-identical.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test init_codex install`
- **Dependencies:** CODEX-002, CODEX-003, CODEX-005, CODEX-006, CODEX-007, CODEX-008
- **Files:** `crates/kindling/src/commands/init.rs`, `crates/kindling/src/cli.rs`, `CHANGELOG.md`, `ENGINEERING-HISTORY.md`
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
- **Expected Outcome:** `CONTEXT.md` defines the agent term, distinguishes the
  closed hook `--agent` allowlist (`claude`, `codex`, `grok`, `antigravity`)
  from the well-known `scopeIds.agentId` registry (which also includes non-hook
  adapters such as `opencode`, per amended D-012 / `council-702f37da`), the
  difference from `provenance.agentId` (a subagent's id), and the no-backfill
  caveat. `docs/architecture.md` describes the hook entry point with
  `--agent`, and `docs/development.md` gains an "add an agent" recipe. Also note
  `HookError` `#[non_exhaustive]` for `0.6.0`.
- **Validation:** not yet runnable: `pnpm exec oxfmt --check CONTEXT.md docs/architecture.md docs/development.md`
- **Dependencies:** CODEX-003
- **Confidence:** high

### CODEX-012: Document Codex capture for users

- **Status:** Draft
- **Spec:** Installers and consent (docs); Risks (built-in memory); Sequencing
  6; council amendment 15
- **Intent:** Codex users know exactly what kindling records, where it goes,
  and how it relates to Codex's own memories before they install it.
- **Expected Outcome:** `docs/integrations.md` has a Codex section: install and
  uninstall steps, the trust prompt, what is recorded (prompts, tool calls,
  errors; file paths, not file contents; secrets masked; data local), that
  captured tool output is injected into other agents' sessions in the same
  project and the reverse, how it complements Codex's built-in memories, and
  the `agentId` history caveat.
- **Validation:** not yet runnable: `pnpm exec oxfmt --check docs/integrations.md`
- **Dependencies:** CODEX-009, CODEX-011
- **Confidence:** high

### CODEX-013: Record the Codex end-to-end acceptance receipt

- **Status:** Draft
- **Spec:** Validation (End to end, Cross-agent injection); module exit
- **Intent:** Prove the user outcome on a real machine, not only in tests.
- **Expected Outcome:** A dated receipt in this module: fresh project, binary
  only, `kindling init --codex`, one Codex session, then
  `kindling search --agent codex <term> --max 50` lists its tool calls, a
  Claude Code SessionStart in the same project injects that context, and a
  Codex SessionStart injects Claude Code context.
- **Validation:** receipt recorded in this module with the Codex and kindling
  versions used
- **Dependencies:** CODEX-004, CODEX-010, CODEX-012
- **Confidence:** medium

## Risks

- **Codex hook schema churn.** Codex has renamed hook events before. Fixtures
  pin a Codex version; parsing stays permissive and hooks fail open.
- **Trust re-prompts.** Codex trusts the exact hook definition, so an unstable
  binary path forces re-trust after every upgrade. CODEX-009's path vetting
  and byte-identical re-runs guard this.
- **Silent loss on version skew.** An older binary ignores `--agent` and exits 0. CODEX-009 checks `<bin> --version` and refuses an older binary.
