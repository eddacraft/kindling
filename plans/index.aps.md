<!-- This document indexes active work; modules own item status. -->

# kindling — Plan Index

| Field   | Value       |
| ------- | ----------- |
| Status  | In Progress |
| Owner   | @aneki      |
| Created | 2026-03-14  |
| Updated | 2026-12-19  |

## Current state

Latest published release: **v0.5.0** (2026-12-12). The Rust engine, daemon,
CLI, hooks, client and runtime ship as binaries, a VSIX and crates; the thin
TypeScript packages are private source and npm is retired (D-010).
`generic-event@1` ships in this release.

The **Modules** table is the live plan. [completed.aps.md](./completed.aps.md)
indexes released work. The [archive](./archive/README.md) holds historical
detail. Merged work stays active until release inclusion and acceptance
evidence are recorded. Planning discoveries live in [issues.md](./issues.md).

## Modules

| Module                                                                                        | Focus                                                         | Status      | Items |
| --------------------------------------------------------------------------------------------- | ------------------------------------------------------------- | ----------- | ----- |
| [05-rust-port](./modules/05-rust-port.aps.md)                                                 | Native/plugin acceptance and lifecycle closeout               | In Progress | 4     |
| [07-intent-capture-events](./modules/07-intent-capture-events.aps.md)                         | Restore or retire intent events (GH-215; KINTENT-007 on hold) | Blocked     | 7     |
| [08-conversion-surface](./modules/08-conversion-surface.aps.md)                               | Release acceptance, remaining CLI and docs                    | In Progress | 9     |
| [09-public-direction-and-contribution](./modules/09-public-direction-and-contribution.aps.md) | Public roadmap and contributor projection                     | In Progress | 5     |
| [11-cryptographic-foundation-adoption](./modules/11-cryptographic-foundation-adoption.aps.md) | Qualified checkpoints and scoped confidentiality              | Draft       | 8     |
| [12-engine-hardening](./modules/12-engine-hardening.aps.md)                                   | Client, server and test hardening from needs-design issues    | Complete    | 6     |
| [13-summary-lifecycle](./modules/13-summary-lifecycle.aps.md)                                 | Session digests and forget-aware summaries                    | Complete    | 2     |
| [14-generic-event-extensions](./modules/14-generic-event-extensions.aps.md)                   | `generic-event-list@1` and `generic-event-prune@1`            | Blocked     | 2     |
| [15-codex-hook-capture](./modules/15-codex-hook-capture.aps.md)                               | Codex capture plus the `--agent`/`agentId` foundation         | Draft       | 13    |
| [16-grok-build-hook-capture](./modules/16-grok-build-hook-capture.aps.md)                     | Grok Build capture, agent detection, double capture           | Draft       | 9     |
| [17-antigravity-hook-capture](./modules/17-antigravity-hook-capture.aps.md)                   | Antigravity verification spike (build items after the spike)  | Draft       | 1     |

Counts include blocked work and merged work awaiting release. HARDEN
(2026-12-15/16 merges) and SUMM are Complete on `main` but unreleased, so they
stay in this table until a release includes them, then roll into the completed
index. Modules own
item status and acceptance detail. Retrieval performance (PERF-001..004) and
the downstream integration surface (KINTEG, closed by KINTEG-015e's
post-publish crates.io round-trip on 2026-12-14) are Complete in v0.5.0 and
live in the [completed index](./completed.aps.md). Any 0.4.x patch still comes
from `release/0.4`; 0.4.x never supports `generic-event@1`.

## What's next

- **Native and release acceptance:** PORT-010/014/015 and C0/C2/C12 still need
  native install, plugin and editor receipts, the demo embed and hosted-docs
  evidence. Release assets alone do not prove those journeys.
- **Needs-design issues (2026-12-16):** HARDEN-001..006 (PRs #673, #679, #681,
  #680, #683, #674) and SUMM-001/002 (PRs #678, #686; schema revision 10) are
  merged and Complete, awaiting a release. GEVX-001 is Blocked: design approved
  by the operator, build gated until anvil pins kindling 0.5.x and KFIT-007 or
  KFIT-010 leaves Draft. GEVX-002 is Blocked on a downstream retention ADR
  amendment (downstream issue #8761). KINTENT-007 is on hold by the operator
  (council recommendation on #215). #505 was already fixed by `8c21e28` and has
  no item.
- **Multi-agent hook capture & universal surface (2026-12-19, `council-702f37da`):**
  **CODEX-002/003** merged in PR #701 (`38732ad`); **CODEX-004** (`kindling search --agent`)
  is Ready. Finish Module 15 (Codex) and pull **#695** (untrusted-data framing +
  origin labels in `inject.rs`) forward before widening cross-agent injection.
  Post-Codex priority: open a discuss-first spec for a **read-only `kindling mcp`**
  server (`search`, `status` only — no model-callable `pin`/`forget`/`append`) and
  evaluate Cursor hooks ahead of Module 16 (Grok Build) and Module 17 (`AGY-001`
  spike). Track `HookError` `#[non_exhaustive]` for the next minor/breaking release
  (`0.6.0`).
- **OpenCode plugin (module 08):** **C13** merged in PR #700 (`fc620dc`, awaiting
  release & live OpenCode acceptance). **C13b** (OpenCode hardening: `agentId:
  "opencode"` attribution, Amendment 9 installer safety + `--uninstall`, Bash-only
  result capture) is **Ready**.
- **Blocked and deferred:** KINTENT-001..006 remain blocked on GH-215;
  PORT-020 keeps the deferred 1.0.0 decision and anvil TypeScript-bridge
  follow-up.
- **Not authorised by prerequisites:** PUBDIR-003..007 and conversion C9..C11/
  C14 remain Draft. KCRYP-001..008 remain Draft behind external versioned
  capability and public-safe distribution gates.

## Archives

| Content                                       | Location                                                                                            |
| --------------------------------------------- | --------------------------------------------------------------------------------------------------- |
| Released and superseded APS module detail     | [completed.aps.md](./completed.aps.md) and [archive/modules/](./archive/modules/)                   |
| Completed delivery plans                      | [archive/execution/](./archive/execution/)                                                          |
| Post-merge evidence                           | [archive/reviews/post-merge/](./archive/reviews/post-merge/)                                        |
| Reconciliation and repository-hygiene history | [archive/reconciliation/](./archive/reconciliation/) and [maintenance.md](./archive/maintenance.md) |
| Superseded or implemented design specs        | [archive/specs/](./archive/specs/)                                                                  |
| Cross-repository brainstorm                   | [archive/brainstorms/](./archive/brainstorms/)                                                      |
| Retired Node-era implementation plans         | [archive/node-era/](./archive/node-era/)                                                            |
| Early external research                       | [docs/archive/research/](../docs/archive/research/)                                                 |

Archived content is historical. It does not authorise new execution.

## Decisions

- **D-001, D-002:** Superseded by D-003.
- **D-003:** Dual-maintain Rust and TypeScript — _superseded by D-005_.
- **D-004:** Supersede modules 02 and 03 with module 05 (2026-04-15); their old
  statuses do not authorise work.
- **D-005:** Rust is the only engine; non-Rust consumers use thin clients over
  the local daemon (2026-05-03). npm distribution details are superseded by D-010.
- **D-006:** Triage anvil's integration wishlist as module 06 (2026-06-22), not
  as scattered additions to module 05.
- **D-007:** npm binary platform packages — _superseded by D-010_.
- **D-008:** Add `kindling-runtime` as the anvil-first attach-or-start and
  spooled-client facade (2026-06-24); see the
  [runtime design](./specs/2026-06-24-kindling-runtime-design.md).
- **D-009:** Add a keyset-paginated list API without server-side aggregation and
  an opt-in spool cap trimmed oldest-first inside the flush lock (2026-06-26);
  see the [read API and spool design](./specs/2026-06-26-kindling-read-api-and-spool-cap-design.md).
- **D-010:** Stop npm publication; distribute through Cargo, Homebrew,
  `install.sh` and GitHub Release assets, with TypeScript packages kept private
  (2026-10-21).
- **D-011:** Ship keyed durable `generic-event@1` in final 0.5.0 without a release
  candidate, with a release freeze between 015a and 015d (2026-11-19); see the
  [generic-event design](./specs/2026-11-18-generic-event-keyed-append-design.md).
- **D-012:** Approve the multi-agent hook capture surface (2026-12-17; amended
  2026-12-19 per `council-702f37da`): `kindling hook --agent` (closed hook
  allowlist), `kindling init --codex|--grok` with `--uninstall` and `--bin`,
  `kindling search --agent`, `run_hook_with_agent`, `dispatch_with_agent`, and
  `scopeIds.agentId` from a documented well-known registry that distinguishes
  hook selectors from non-hook adapters (adding `opencode` so OpenCode captures
  are attributed). A `--project` install mode is not approved. Post-Codex
  priority: pull `#695` forward, then pursue a discuss-first read-only
  `kindling mcp` spec + Cursor hooks ahead of Grok/Antigravity. No target
  release yet. See the
  [amended spec](./specs/2026-11-15-multi-agent-hook-capture-design.md#council-design-outcome-2026-12-17)
  and modules 15-17.
