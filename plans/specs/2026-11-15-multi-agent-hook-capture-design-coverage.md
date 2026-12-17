# Coverage: multi-agent hook capture spec

| Field   | Value                                                                                            |
| ------- | ------------------------------------------------------------------------------------------------ |
| Spec    | [2026-11-15-multi-agent-hook-capture-design.md](./2026-11-15-multi-agent-hook-capture-design.md) |
| Version | Amended 2026-12-17 (council `plan-c44bc986` REPLAN, `plan-c938154d` REPAIR; D-012)               |
| Modules | 15 (CODEX), 16 (GROK), 17 (AGY)                                                                  |

Every requirement has one placement. "Constraint" means it is one of the
spec's [Invariants](./2026-11-15-multi-agent-hook-capture-design.md#invariants),
which bind every item. Re-run this table in check mode when the spec changes.

## Requirements

| Spec section                   | Requirement                                                      | Placement                                    |
| ------------------------------ | ---------------------------------------------------------------- | -------------------------------------------- |
| Decision                       | Record the originating agent in `scopeIds.agentId`               | CODEX-003                                    |
| Decision                       | Closed value list `claude`/`codex`/`grok`/`antigravity`          | CODEX-011                                    |
| Decision                       | No backfill of earlier history; docs say so                      | CODEX-011                                    |
| Decision                       | SessionStart injection never filters by `agentId`                | constraint                                   |
| Goals                          | Codex captured with Claude Code fidelity                         | module 15 exit (CODEX-013)                   |
| Goals                          | Grok Build captured with Claude Code fidelity                    | module 16 exit (GROK-009)                    |
| Goals                          | Antigravity path possible, behind an experimental flag           | AGY-001, then later items                    |
| Goals                          | One mapping and masking pipeline, no per-agent forks             | constraint                                   |
| Goals                          | Opt-in, transparent, re-runnable installers with uninstall       | CODEX-009                                    |
| Non-Goals                      | No config edits without `init --<agent>`                         | constraint                                   |
| Non-Goals                      | No replacing agents' built-in memory                             | non-goal                                     |
| Non-Goals                      | No schema changes                                                | non-goal                                     |
| Non-Goals                      | Cursor and Gemini CLI                                            | future: out of scope for this plan           |
| Findings: Codex                | Current parser accepts the payload (confirm)                     | CODEX-005                                    |
| Findings: Codex                | `apply_patch` → `file_diff`                                      | CODEX-006                                    |
| Findings: Codex                | Failure detection in PostToolUse                                 | CODEX-007                                    |
| Findings: Codex                | `init --codex`                                                   | CODEX-009                                    |
| Findings: Codex                | Built-in memories positioning in docs                            | CODEX-012                                    |
| Findings: Grok                 | Confirm snake_case alias behaviour by fixture                    | GROK-001                                     |
| Findings: Grok                 | Recognise a Grok payload regardless of `--agent`                 | GROK-003                                     |
| Findings: Grok                 | Grok tool-name table                                             | GROK-002                                     |
| Findings: Grok                 | Confirm injection reply key and nesting                          | GROK-005                                     |
| Findings: Grok                 | `init --grok` with the `settings.json` warning                   | GROK-006                                     |
| Findings: Antigravity          | Normalizer, lifecycle, tool table, `injectSteps`, installer      | AGY-001 (spike); build items later           |
| Design: Hook entry point       | `kindling hook --agent`, default `claude`                        | CODEX-002                                    |
| Design: Agent detection        | Payload wins over `--agent`; record `agentHint`                  | GROK-003                                     |
| Design: Normalization          | `HookInput` is the normalized event                              | decision: council amendment 2                |
| Design: Normalization          | Project-root resolution unchanged                                | constraint                                   |
| Design: Observation ids        | Reuse the #372 key for every agent                               | constraint                                   |
| Design: Observation ids        | Each agent's ids proven unique and free of `:`                   | CODEX-005, GROK-001, AGY-001 (one per agent) |
| Design: Tool-name tables       | Canonical tools; unknown names fall back                         | CODEX-006 (Codex), GROK-002 (Grok)           |
| Design: Output formatting      | Per-agent SessionStart envelope                                  | CODEX-008 (Codex), GROK-005 (Grok)           |
| Design: Output formatting      | Per-agent PreCompact check                                       | CODEX-005 (Codex), GROK-001 (Grok)           |
| Design: Installers and consent | Opt-in, one named entry, prints, idempotent, stable path, trust  | CODEX-009                                    |
| Design: Installers and consent | `--uninstall` removes exactly what was added                     | CODEX-010 (Codex), GROK-007 (Grok)           |
| Design: Installers and consent | Per-agent plugins as an alternative                              | deferred (module non-goal)                   |
| Design: Installers and consent | User docs say plainly what is recorded                           | CODEX-012 (Codex), GROK-008 (Grok)           |
| Sequencing                     | Foundation, ids, Codex, Grok, Antigravity, docs                  | module order 15 → 16 → 17                    |
| Sequencing 6                   | `CONTEXT.md`, `architecture.md`, `development.md` recipe         | CODEX-011                                    |
| Validation                     | Real-run fixtures per agent                                      | CODEX-005, GROK-001, AGY-001 (one per agent) |
| Validation                     | Grok payload to `--agent claude` tagged `grok`                   | GROK-003                                     |
| Validation                     | Double capture leaves one observation                            | GROK-004                                     |
| Validation                     | Cross-agent injection                                            | CODEX-008                                    |
| Validation                     | Claude reply byte-for-byte unchanged                             | CODEX-001                                    |
| Validation                     | Installer re-run leaves config byte-identical                    | CODEX-009                                    |
| Validation                     | End to end per agent                                             | CODEX-013 (Codex), GROK-009 (Grok)           |
| Risks                          | Schema churn                                                     | module risks; fixtures pin versions          |
| Risks                          | Antigravity opacity                                              | AGY-001                                      |
| Risks                          | Overlap with built-in memory                                     | CODEX-012                                    |
| Risks                          | Consent drift                                                    | CODEX-009                                    |
| Open question 1                | Grok's full tool-name list                                       | GROK-001                                     |
| Open question 2                | Grok injection envelope                                          | GROK-001 (answer), GROK-005 (build)          |
| Open question 3                | Richer `apply_patch` diff content                                | closed: out of scope (amendment 6)           |
| Open question 4                | Antigravity payload, `injectSteps`, config paths, `SessionStart` | AGY-001                                      |
| Open question 5                | Installers vs plugins                                            | decision: installers first (amendment 1)     |
| Open question 6                | anvil sessions tag `agentId`                                     | CODEX-011 (contract); anvil request          |
| Open question 7                | Re-check findings against official docs                          | CODEX-005, GROK-001, AGY-001 (one per agent) |

The anvil request is downstream issue #8807, in a private repository. kindling's
part is the `agentId` contract in CODEX-011; anvil adopts the field after that
lands.

## Council amendments

| Amendment | Placement                                                    |
| --------- | ------------------------------------------------------------ |
| 1         | module structure (15, 16, 17); GROK-006 extracts shared code |
| 2         | decision; AGY later items                                    |
| 3         | CODEX-002, GROK-003                                          |
| 4         | CODEX-001, CODEX-003                                         |
| 5         | CODEX-006, GROK-002                                          |
| 6         | CODEX-006                                                    |
| 7         | CODEX-003                                                    |
| 8         | CODEX-002, CODEX-009                                         |
| 9         | CODEX-009, CODEX-010, GROK-006                               |
| 10        | constraint                                                   |
| 11        | CODEX-005, GROK-001, AGY-001                                 |
| 12        | CODEX-004                                                    |
| 13        | CODEX-011; anvil request (downstream #8807)                  |
| 14        | module 17                                                    |
| 15        | #695 (origin labels and framing); CODEX-012, GROK-008 (docs) |
| 16        | CODEX-009, GROK-006 dependencies                             |

## Candidates

Wanted by the decomposition, not supported by the spec. Proposals only; not
written as items.

- **More `agentId` values.** The OpenCode and VS Code adapters could tag
  `opencode` and `vscode` once the closed list exists. The spec covers hook
  agents only.
- **`kindling status` lists installed agent hooks.** It would show which agents
  are wired and whether a hook points at a stale binary. No spec section asks
  for it.
