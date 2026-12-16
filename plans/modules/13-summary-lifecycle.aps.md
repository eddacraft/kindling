# Summary Lifecycle

| ID   | Owner  | Status   |
| ---- | ------ | -------- |
| SUMM | @aneki | Complete |

**Last reviewed:** 2026-12-16. Both items merged on `main`; the module stays
in the live index until a release includes them (see the index).

## Purpose

Make capsule summaries trustworthy carry-forward records: something writes one
when a Claude Code session ends, and forgetting an observation stops its
content from resurfacing through a summary. Both items change retention,
redaction or public close behaviour, which CONTRIBUTING.md puts in the
"Discuss first" lane, so both stay `Draft` until the maintainer records the
decision named in each item.

## In Scope

- How `forget` relates to summaries, including the current-summary tier.
- A deterministic, model-free digest written when a capsule closes.

## Out of Scope

- Model-generated or LLM summaries (VISION principle 3).
- Recovery of abandoned capsules that never receive SessionEnd.
- Changing the one-summary-per-capsule constraint.

## Interfaces

**Depends on:** closed capsule-lifecycle fixes #333 (observations attach to
the session capsule) and #334 (capsule closes at SessionEnd), and the
current-summary tier from #339/#351. All are merged.

**Exposes:** schema revision 10 (SUMM-001) and new close behaviour on
`CloseCapsuleOptions`/`PATCH /v1/capsules/{id}/close` (SUMM-002).

## Ready Checklist

- [x] Problems confirmed on `main` (`54b85c9`)
- [x] Options and recommendations recorded
- [x] Maintainer decisions recorded for SUMM-001 and SUMM-002 (council option D for SUMM-001, option A for SUMM-002)

## Work Items

### SUMM-001: Forgetting an observation hides summaries that may restate it

- **Issue:** [#365](https://github.com/eddacraft/kindling/issues/365)
- **Status:** Complete. Evidence: PR #678, merge `aefac08` (schema revision 10).
- **Still applies (historical, as shaped 2026-12-15):** `KindlingService::forget`
  (`crates/kindling-service/src/service.rs:489-492`) only calls
  `redact_observation`. The `summaries` table has no redaction state
  (`schema/schema.sql`, revision 9), and tier 2 returns the latest closed
  summary in scope for every query. The implementation on local branch
  `fix/forget-hides-summaries` was held for exceeding the 10% p50 latency budget
  ([measurements](https://github.com/eddacraft/kindling/issues/365#issuecomment-7405339948));
  no answer is recorded.
- **Intent:** After `forget`, no summary of a capsule containing the forgotten
  observation is returned by retrieval, current-summary context or
  pre-compact/resume context.
- **Proposed design (recommended option C):**
  - Add a `redacted` flag to `summaries` in an additive schema revision, with a
    one-off backfill that flags summaries of capsules that already contain a
    redacted observation. `minReader` stays 6.
  - `forget` flags the summary of every capsule containing the observation, in
    the same transaction as the observation redaction.
  - Flagged summaries are skipped by the current-summary tier (which falls back
    to the next eligible summary, matching the held branch), by summary search
    candidates even with `includeRedacted`, and by session-start, resume and
    pre-compact context. Export carries the flag; pins on a flagged summary
    are not injected.
  - `docs/retrieval-contract.md`'s redaction section covers summaries.
  - Once SUMM-002 populates `evidence_refs`, digest summaries are flagged only
    when the forgotten observation is in their evidence.
- **Options:**
  - A. No schema change: walk summaries newest first and exclude a
    per-query tainted-capsule set. Measured at about 15 ms flat per search,
    over budget for fast queries.
  - B. A plus a partial index on redacted observations. Schema revision, still
    a read-time check, not yet measured.
  - C. A `summaries.redacted` flag set by `forget` (recommended). Reads become
    a column filter; the cost moves to the rare `forget`, and the flag is what
    direct summary forgetting needs later.
- **Decision needed (maintainer):** choose A, B or C; confirm fallback to the
  next eligible summary rather than an empty tier; confirm export behaviour.
- **Superseded by decision (council option D, 2026-12-15):** the proposed
  design above is replaced. Redaction covers the whole capsule: database
  triggers set `summaries.redacted` and overwrite the content whenever any
  observation linked to the capsule is redacted. This supersedes the bullet
  expecting redaction only through `evidence_refs`, so a digest is redacted
  when its capsule holds a forgotten observation, not only when the
  observation is in the digest's evidence. Shipped as schema revision 10
  (additive; `minReader` stays 6).
- **Performance budget:** at most a 10% p50 regression OR +0.2 ms absolute,
  whichever is looser, on the seeded benchmark.
- **Expected Outcome:** Forgetting an observation removes its capsule's
  summary from every retrieval and context surface. The seeded benchmark from
  the issue (220k observations, 1,100 capsules) stays within the budget above
  (10% p50 or +0.2 ms absolute, whichever is looser) for all four query shapes.
- **Validation:** `cargo test -p kindling-store -p kindling-provider -p kindling-service`;
  `cargo test -p kindling-server --test api`; the issue's seeded
  `kindling-bench` comparison against `main`; schema drift gates
  (`scripts/sync-vendored-schema.sh`, `cargo test -p kindling-types --features ts-rs`)
- **Files:** `schema/`, `crates/kindling-store/`, `crates/kindling-provider/`,
  `crates/kindling-service/src/service.rs`, `docs/retrieval-contract.md`,
  `CHANGELOG.md`, `ENGINEERING-HISTORY.md`
- **Confidence:** medium

### SUMM-002: Write a deterministic session digest when a capsule closes

- **Issue:** [#348](https://github.com/eddacraft/kindling/issues/348)
- **Status:** Complete. Evidence: PR #686, merge `407c019`.
- **Still applies (historical, as shaped 2026-12-15):** SessionEnd (`crates/kindling/src/hook/mod.rs:707-732`)
  stores a summary only from `input.summary`, which Claude Code never sends
  (`hook/input.rs:168-170`). `close_capsule`
  (`crates/kindling-service/src/service.rs:235-255`) stores nothing when
  `generate_summary` is set without content, and always leaves
  `evidence_refs` empty. No first-party caller sends `generate_summary: true`
  without content (CLI `commands/capsule.rs:84-100`, OpenCode and VS Code
  adapters).
- **Intent:** Closing a session leaves a retrievable, traceable summary built
  only from the capsule's own observations.
- **Proposed design (recommended option A):**
  - In the service, `generate_summary: true` with no `summary_content` builds
    a digest from the capsule's observations: files touched, failed commands,
    errors, the last few user prompts and subagent results, each truncated, in
    a fixed order. It is built from already-masked content.
  - `evidence_refs` lists every observation the digest used; `confidence` is a
    fixed, documented 0.5 that marks derived text.
  - The SessionEnd hook sends `generate_summary: true` when the payload has no
    summary. The digest is written at close, inside the existing close
    transaction, so it is searchable, exportable and pinnable.
  - Harness-supplied summaries (for example PostCompact `compact_summary`) stay
    observations; the one-summary-per-capsule constraint is unchanged.
  - `docs/architecture.md` and `docs/retrieval-contract.md` describe the
    digest; `CONTEXT.md` keeps its summary definition.
- **Options:**
  - A. Service-side digest triggered by `generate_summary` without content
    (recommended): every integration gets it through `close_capsule`, and the
    flag finally does what its name says.
  - B. Hook-side digest built by the SessionEnd hook over the daemon. Narrower,
    but only Claude Code benefits, and it must fit SessionEnd's 1.5 s budget.
  - C. Compute the digest at read time with no stored row. Never stale and
    covers abandoned capsules, but it is invisible to FTS, export and pins.
- **Decision needed (maintainer):** choose A, B or C; confirm the digest
  content list and the 0.5 confidence. Sequence after the SUMM-001 decision,
  because a digest restates observation content by design.
- **Expected Outcome:** Piping the documented Claude Code SessionEnd payload
  into `kindling hook session-end` after a captured session writes one summary
  whose `evidence_refs` are observations of that capsule. The next session's
  SessionStart injects it. The same input always yields byte-identical digest
  text.
- **Validation:** `cargo test -p kindling-service`;
  `cargo test -p eddacraft-kindling --test e2e`;
  `cargo test -p kindling-server --test api`
- **Dependencies:** SUMM-001 decision
- **Files:** `crates/kindling-service/src/service.rs`,
  `crates/kindling/src/hook/mod.rs`, `docs/architecture.md`,
  `docs/retrieval-contract.md`, `CHANGELOG.md`, `ENGINEERING-HISTORY.md`
- **Confidence:** medium
