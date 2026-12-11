<!-- This document indexes active work; modules own item status. -->

# kindling — Plan Index

| Field   | Value       |
| ------- | ----------- |
| Status  | In Progress |
| Owner   | @aneki      |
| Created | 2026-03-14  |
| Updated | 2026-12-11  |

## Current state

Latest published release: **v0.4.1** (2026-11-10). `main` carries unreleased
0.5.0 work. The Rust engine, daemon, CLI, hooks, client and runtime ship as
binaries, a VSIX and crates; the thin TypeScript packages are private source and
npm is retired (D-010).

The **Modules** table is the live plan. [completed.aps.md](./completed.aps.md)
indexes released work. The [archive](./archive/README.md) holds historical detail.
Merged work stays active until release inclusion and acceptance evidence are
recorded. Planning discoveries live in [issues.md](./issues.md).

## Modules

| Module                                                                                        | Focus                                            | Status      | Items |
| --------------------------------------------------------------------------------------------- | ------------------------------------------------ | ----------- | ----- |
| [05-rust-port](./modules/05-rust-port.aps.md)                                                 | Native/plugin acceptance and lifecycle closeout  | In Progress | 4     |
| [06-downstream-integration-surface](./modules/06-downstream-integration-surface.aps.md)       | Adapter fixtures and `generic-event@1`           | In Progress | 8     |
| [07-intent-capture-events](./modules/07-intent-capture-events.aps.md)                         | Restore or retire intent events (GH-215)         | Blocked     | 6     |
| [08-conversion-surface](./modules/08-conversion-surface.aps.md)                               | Release acceptance, CLI depth and docs           | In Progress | 12    |
| [09-public-direction-and-contribution](./modules/09-public-direction-and-contribution.aps.md) | Public roadmap and contributor projection        | In Progress | 5     |
| [10-retrieval-performance](./modules/10-retrieval-performance.aps.md)                         | Scope-bounded retrieval performance              | In Progress | 4     |
| [11-cryptographic-foundation-adoption](./modules/11-cryptographic-foundation-adoption.aps.md) | Qualified checkpoints and scoped confidentiality | Draft       | 8     |

Counts include blocked work and merged work awaiting release. Modules own item
status and acceptance detail.

## What's next

- **KINTEG-015e is Ready; release prep is in PR #496.** The `keyed-durable`
  bench group (#474), docs sweep (#475) and report-only APFS evidence (#503)
  are on `main`. PR #496 carries the 0.5.0 version bump and ext4 gate evidence.
  Merge, the release-commit failpoint matrix, notes promotion, crates.io
  publication, the `v0.5.0` tag, GitHub Release and post-publish install remain.
  `main` advertises `generic-event@1`, labels every response with its
  daemon instance, and carries the unreleased 0.5.0 contract. Any 0.4.x patch
  still comes from `release/0.4`. 0.4.x never supports `generic-event@1`.
- **Native and release acceptance:** PORT-010/014/015 and C0/C2/C12 still need
  native install, plugin and editor receipts, the demo embed and external-docs
  evidence. Release assets alone do not prove those journeys.
- **Merged but unreleased:** KINTEG-007, KINTEG-015a..d, KINTEG-016 and
  PERF-001..004 wait for 0.5.0. KINTENT-001..006 remain blocked on GH-215;
  PORT-020 keeps the deferred 1.0.0 decision and anvil bridge follow-up.
- **Not authorised by prerequisites:** PUBDIR-003..007 and conversion C5..C11/
  C13/C14 remain Draft. KCRYP-001..008 remain Draft behind external versioned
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
