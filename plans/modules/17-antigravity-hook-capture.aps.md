# Antigravity Hook Capture (Spike)

| ID  | Owner  | Status |
| --- | ------ | ------ |
| AGY | @aneki | Draft  |

**Last reviewed:** 2026-12-17. Spike only. Shaped from the
[multi-agent hook capture spec](../specs/2026-11-15-multi-agent-hook-capture-design.md)
after council design sessions `plan-c44bc986` (REPLAN, amendment 14) and
`plan-c938154d` (REPAIR). D-012 approves
the integration surface; no target release is set.

## Purpose

Find out what Google Antigravity's hooks really send and read, so a later
planning pass can decide whether and how kindling captures it. Every
Antigravity detail in the spec comes from third-party write-ups of a
closed-source tool, so no build item is drafted until a real `agy` binary
has been observed.

**Exit criterion:** AGY-001's findings and fixtures are recorded, and a
planning PR either drafts the Antigravity build items or records that kindling
will not support Antigravity yet.

## In Scope

- A verification spike against a real `agy` binary, answering spec open
  question 4 and the capsule-close question.

## Out of Scope

Later work, drafted only after AGY-001, behind `--experimental`:

- An Antigravity normalizer that converts its payload into a `HookInput`
  (council amendment 2).
- A `pre-invocation` handler and `injectSteps` formatter, which needs a
  reviewed public API change or must stay private (council amendment 3).
- Capsule close beyond the daemon's 24-hour abandoned-capsule sweep (#373).
- `kindling init --antigravity --experimental` with absolute binary paths.
- Keeping experimental Antigravity captures out of other agents' injection by
  default (council amendment 15; origin labels and framing in
  [#695](https://github.com/eddacraft/kindling/issues/695)).

## Interfaces

**Depends on:** nothing to run the spike. Later build items depend on module
15's foundation.

**Exposes:** fixtures and a findings note only.

**Constraints:** the spec's [Invariants](../specs/2026-11-15-multi-agent-hook-capture-design.md#invariants)
bind any later item. Never synthesize a `tool_use_id` from `stepIdx`
(council amendment 11).

## Ready Checklist

- [x] Spec reconciled with `main` and amended after council design
- [x] Discuss-first approval of the integration surface recorded (D-012)
- [ ] Access to a real `agy` binary on a test machine, with synthetic data only

## Work Items

### AGY-001: Verify Antigravity's hook contract against a real `agy`

- **Status:** Draft
- **Spec:** Findings (Antigravity); Open questions 4 and 7; Risks (Antigravity
  opacity); council amendments 11 and 14
- **Intent:** Decide Antigravity support from observed behaviour, not
  third-party reports.
- **Expected Outcome:** Fixtures from a real `agy` run (version pinned) and a
  findings note answering: the payload shape and tool names; whether
  `SessionStart` fires; whether `Stop` fires once per conversation or after
  every turn; the `PreInvocation` `injectSteps` reply shape; the global config
  path for the IDE and the CLI; the trusted-workspace rules; which field, if
  any, is a unique, `:`-free tool-use id. The note ends with a recommendation:
  close capsules on a conversation-ending event, use hook-side close
  (option (a)), or rely on the 24-hour sweep, and whether to build at all.
- **Validation:** findings note and fixtures committed under
  `crates/kindling/tests/fixtures/antigravity/`, reviewed in a planning PR
- **Dependencies:** none
- **Confidence:** low

## Risks

- **Closed source, inconsistent docs.** Antigravity's config paths and events
  differ between sources. The spike exists so no build item depends on them.
- **Unstable surface.** Findings may age quickly; the note records the `agy`
  version and date.
