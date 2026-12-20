# Grok Build Hook Capture

| ID   | Owner  | Status |
| ---- | ------ | ------ |
| GROK | @aneki | Draft  |

**Last reviewed:** 2026-12-17. All items are `Draft`. Shaped from the
[multi-agent hook capture spec](../specs/2026-11-15-multi-agent-hook-capture-design.md)
after council design sessions `plan-c44bc986` (REPLAN) and `plan-c938154d`
(REPAIR). D-012 approves the integration surface; no target release is set.

## Purpose

Capture xAI Grok Build sessions, and keep them correctly attributed and
stored once even when a kindling hook in Claude Code's `settings.json` also
fires under Grok. Builds on module 15's foundation (`--agent`, `agentId`
tagging, `search --agent`, the Codex installer).

**Exit criterion:** in a fresh project with only the `kindling` binary
installed, `kindling init --grok` and one Grok Build session leave its tool
calls, classified by kind, in `kindling search --agent grok <term> --max 50`
(a word from the session's commands); the same tool event delivered through
both a `settings.json` hook and the Grok hook is stored once as
`agentId: "grok"`. SessionStart injection into Grok is claimed only if
GROK-005 is complete.

## In Scope

- Grok fixtures from a real run, answering spec open questions 1 and 2.
- A Grok tool-name table (names and input keys) and the `grok` selector value.
- Payload-based agent detection and `agentHint` provenance.
- The double-capture guarantee for tool events.
- Grok SessionStart injection, once the reply envelope is confirmed.
- `kindling init --grok` and `--uninstall`, with the `settings.json` warning.
- Grok integration docs.

## Out of Scope

- Grok plugins (`.grok/plugins/`) and a `--project` install mode.
- Deduplicating prompts and subagent stops across double-wired hooks (they
  have no `tool_use_id`; the installer warning is the guard).
- Bypassing `/hooks-trust` or passing `--trust`.

## Interfaces

**Depends on:** module 15 (CODEX-002, CODEX-003, CODEX-004, CODEX-009,
CODEX-010, CODEX-011) and the #372 tool-event id key.

**Exposes:** `kindling hook --agent grok`, `kindling init --grok [--uninstall]`,
and the shared installer code extracted from CODEX-009.

**Constraints:** the spec's [Invariants](../specs/2026-11-15-multi-agent-hook-capture-design.md#invariants)
bind every item.

## Ready Checklist

GROK-001 (fixtures only) can be promoted without the gates below. The gates
apply to GROK-002 and later items.

- [x] Spec reconciled with `main` and amended after council design
- [x] Discuss-first approval of the integration surface recorded (D-012)
- [x] Module 15 foundation items (CODEX-002, CODEX-003) complete (PR #701, `38732ad`)
- [ ] Grok findings verified against official docs and a real run (GROK-001)
- [ ] Target release named (needed before GROK-006, the installer, ships)

## Work Items

### GROK-001: Verify Grok findings and record real-run fixtures

- **Status:** Draft
- **Spec:** Findings (Grok Build); Open questions 1, 2 and 7; council
  amendment 11
- **Intent:** Grok support is built on what a pinned Grok Build release
  actually sends and reads.
- **Expected Outcome:** Fixtures recorded from a real Grok Build run (version
  pinned) for each event kindling registers, plus a findings note: the full
  tool-name list against `claude_names_for`; whether Grok reads
  `additional_context` top-level or under `hookSpecificOutput`, and whether it
  accepts camelCase; session and tool-use ids unique and free of `:`;
  SessionEnd and PreCompact behaviour; that the snake_case aliases reach
  `HookInput`.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test capture_grok fixtures_parse`
- **Dependencies:** none
- **Files:** `crates/kindling/tests/fixtures/grok/`
- **Confidence:** medium

### GROK-002: Classify Grok tool calls through a tool-name table

- **Status:** Draft
- **Spec:** Findings (Grok, kindling needs); Tool-name tables; council
  amendments 5 and 16
- **Intent:** Grok tool calls become commands and file changes, not generic
  `tool_call` observations.
- **Expected Outcome:** `kindling hook --agent grok` is accepted. Grok-native
  names and their input keys map to kindling's canonical tools before the
  result-reading check runs; `run_terminal_command` becomes a `command`;
  file-writing tools record paths only; `content` uses the canonical name and
  provenance keeps `rawToolName`; unknown names keep today's fallback.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test capture_grok tool_table`
- **Dependencies:** CODEX-003, GROK-001
- **Files:** `crates/kindling/src/hook/mapping.rs`, `CHANGELOG.md`, `ENGINEERING-HISTORY.md`
- **Confidence:** medium

### GROK-003: Detect the agent from the payload

- **Status:** Draft
- **Spec:** Agent detection; council amendment 3; council invariants
- **Intent:** A Grok event reaching a hook wired for Claude Code is still
  tagged and classified as Grok.
- **Expected Outcome:** A Grok payload delivered to
  `kindling hook --agent claude` is tagged `agentId: "grok"` and uses the Grok
  tool table. Detection matches fixed top-level signature keys inside the
  existing single lenient parse, before tool results are decoded (results are
  held raw until then), through a private side struct, not new `HookInput`
  fields; payload text is never copied into `agentId`. The disagreement is
  recorded as a sanitized `agentHint` in provenance; Claude Code and Codex
  payloads are unaffected.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test capture_grok detection`
- **Dependencies:** CODEX-002, CODEX-003, GROK-001, GROK-002
- **Files:** `crates/kindling/src/hook/input.rs`
- **Confidence:** medium

### GROK-004: Store a double-captured Grok tool event once

- **Status:** Draft
- **Spec:** Observation ids; Risks (Double capture); council amendment 11
- **Intent:** Users who wired kindling into `settings.json` and installed the
  Grok hook don't get duplicate tool rows.
- **Expected Outcome:** The same Grok tool event appended through a
  `--agent claude` hook and a `--agent grok` hook leaves one observation,
  tagged `agentId: "grok"` whichever copy arrives first, using the unchanged
  #372 id key.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test capture_grok double_capture`
- **Dependencies:** GROK-003
- **Confidence:** high

### GROK-005: Inject context into Grok sessions

- **Status:** Draft
- **Spec:** Output formatting (Grok Build); Open question 2; council
  amendment 10
- **Intent:** A Grok session starts with the project's memory from every agent.
- **Expected Outcome:** `kindling hook --agent grok session-start` returns the
  reply envelope GROK-001 showed Grok reads; a golden test pins it and asserts
  it has no decision or permission keys. Capture-only Grok support may ship
  before this item.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test capture_grok session_start_envelope`
- **Dependencies:** CODEX-003, GROK-001
- **Confidence:** low

### GROK-006: Install Grok hooks with `kindling init --grok`

- **Status:** Draft
- **Spec:** Findings (Grok, kindling needs); Installers and consent; council
  amendments 8, 9, 10 and 16
- **Intent:** Grok users get capture from the binary alone, and are told when
  an existing hook will make Grok capture twice.
- **Expected Outcome:** `kindling init --grok` writes
  `~/.grok/hooks/kindling.json` under the same rules as CODEX-009, using
  installer code shared with it (merge, atomic write, symlink rule, vetted
  binary path, `<bin> --version` check). It registers only PostToolUse,
  PostToolUseFailure, UserPromptSubmit, SubagentStop and SessionEnd, plus
  SessionStart once GROK-005 is complete and PreCompact if GROK-001 allows it,
  never PreToolUse or PermissionRequest; warns when `~/.claude/settings.json` or
  `settings.local.json` holds a kindling hook; prints the `/hooks-trust`
  notice. A re-run leaves the file byte-identical.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test init_grok install`
- **Dependencies:** CODEX-009, CODEX-010, GROK-001, GROK-002, GROK-003, GROK-004
- **Files:** `crates/kindling/src/commands/init.rs`, `crates/kindling/src/cli.rs`, `CHANGELOG.md`, `ENGINEERING-HISTORY.md`
- **Confidence:** medium

### GROK-007: Remove Grok hooks with `kindling init --grok --uninstall`

- **Status:** Draft
- **Spec:** Installers and consent; Validation (Uninstall)
- **Intent:** Users can take kindling out of Grok cleanly.
- **Expected Outcome:** `--uninstall` removes only what kindling wrote, keeps
  edited entries with a warning, and never touches other hook files.
- **Validation:** not yet runnable: `cargo test -p eddacraft-kindling --test init_grok uninstall`
- **Dependencies:** GROK-006
- **Confidence:** high

### GROK-008: Document Grok capture for users

- **Status:** Draft
- **Spec:** Installers and consent (docs); Sequencing 6; council amendment 15
- **Intent:** Grok users know what kindling records, where it goes, how the
  `settings.json` overlap behaves, and how to uninstall.
- **Expected Outcome:** `docs/integrations.md` has a Grok Build section:
  install, uninstall, `/hooks-trust`, what is recorded, that captured tool
  output is injected into other agents' sessions in the same project and the
  reverse, the `settings.json` double-wiring caveat, and whether injection
  into Grok is supported.
- **Validation:** not yet runnable: `pnpm exec oxfmt --check docs/integrations.md`
- **Dependencies:** GROK-006
- **Confidence:** high

### GROK-009: Record the Grok end-to-end acceptance receipt

- **Status:** Draft
- **Spec:** Validation (End to end, Double capture); module exit
- **Intent:** Prove the user outcome on a real machine.
- **Expected Outcome:** A dated receipt in this module: fresh project, binary
  only, `kindling init --grok`, one Grok session, then
  `kindling search --agent grok <term> --max 50` lists its classified tool
  calls; with a `settings.json` kindling hook also present, each tool event
  is stored once.
- **Validation:** receipt recorded in this module with the Grok Build and
  kindling versions used
- **Dependencies:** CODEX-004, GROK-007, GROK-008
- **Confidence:** medium

## Risks

- **Injection envelope unknown.** A wrong reply key makes Grok drop context
  silently. GROK-005 waits on GROK-001's fixture.
- **Young hook system.** Grok Build was open-sourced in July 2026; fixtures pin
  a version and parsing stays permissive.
