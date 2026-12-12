# Downstream Integration Surface (kindling)

| ID     | Owner  | Status      |
| ------ | ------ | ----------- |
| KINTEG | @aneki | In Progress |

**Last reviewed:** 2026-12-12.

## Purpose

Maintain the mechanism contract consumed by anvil and other integrations.
Delivered items through v0.5.0 are in the
[archive](../archive/modules/06-downstream-integration-surface.aps.md)
and [completed index](../completed.aps.md). KINTEG-015e owns remaining
post-publish acceptance for the 0.5.0 keyed generic-event contract
([design](../specs/2026-11-18-generic-event-keyed-append-design.md)).

## Current contract

- The client spool, daemon dedup, filtered enumeration, handshake and kind
  registry, observability, redaction evidence, TCP authentication, atomic
  capsule close, daemon/db routing checks and scoped-read indexes ship through
  v0.5.0.
- `generic-event@1` ships in v0.5.0: keyed append, lookup and logical forget,
  capability advertisement, the `kindling-runtime` facade, daemon instance
  labelling, and export bundle `"2.0"`. The schema revision is 9
  (`MAX(schema_migrations.version)`); `PRAGMA user_version` stays at 6 so 0.4
  binaries can still open the database.
- `kindling-runtime` is published on crates.io from 0.3.0 through 0.5.0. It
  composes the server and client; it is not a replacement for the shared daemon
  contract. There is no `kindling-spool` crate.
- Keep governance policy in anvil. No remote, multi-tenant, subscription or
  server-side aggregation contract is added here.
- KINTEG-003's claim of completeness under arbitrary concurrent inserts needs
  correction via [GH-186](https://github.com/eddacraft/kindling/issues/186).
  Archiving its delivered API does not close that defect.
- Adapter fixtures for Claude Code, OpenCode and PocketFlow ship in v0.5.0
  (`fixtures/hook-payloads/`, with matching package exports).
- PORT's separate platform and lifecycle closeout does not block work on these
  APIs.

## Ready Checklist

- [x] Delivered dependencies reconciled against publication
- [x] Open fixture acceptance and next-minor scope distinguished
- [x] KINTEG-015 design and release scope approved before implementation
      ([#282](https://github.com/eddacraft/kindling/pull/282), merged 2026-11-19)
- [x] v0.5.0 tagged and published (GitHub Release and crates.io)

## Work Items

### KINTEG-015e: Release prep and 0.5.0 publication

- **Intent:** The published 0.5.0 crates deliver the contract as specified, and
  this is proven both before and after publishing.
- **Expected Outcome:**
  - The ext4 bench gate in
    [Performance](../specs/2026-11-18-generic-event-keyed-append-design.md#performance-contract-and-bench-t3-g-2)
    passes on the release commit. Its results, with the APFS report, are
    recorded in ENGINEERING-HISTORY. A gate failure blocks the release and
    returns the decision to the maintainer. The gate runs the
    `keyed-durable` group in `kindling-bench`.
  - Every document listed in
    [Documentation and release notes](../specs/2026-11-18-generic-event-keyed-append-design.md#documentation-and-release-notes)
    is current, including the macOS caveat and the upgrade note.
  - The pre-publish packaged check in
    [Delivery and release](../specs/2026-11-18-generic-event-keyed-append-design.md#delivery-and-release)
    passes before anything is published.
  - Final 0.5.0 is published, with no release candidate, and tagged. A clean
    install from crates.io repeats the keyed commit, restart and lookup
    round-trip.
- **Reconciliation (2026-12-12):** [v0.5.0](https://github.com/eddacraft/kindling/releases/tag/v0.5.0)
  is published (2026-12-12, tag `b5e6df7999e1cf7c013973ffff02c539531740ff`).
  Seven target archives and the VSIX are attached, each with a checksum.
  crates.io carries all eight publishable workspace crates at 0.5.0. The
  `release.yml` run for the tag concluded success. The `keyed-durable` group
  (#474), docs sweep (#475), APFS report (#503) and version bump with ext4
  evidence (#496) are included. Remaining: a recorded clean install from
  crates.io that repeats the keyed commit, restart and lookup round-trip.
- **Earlier reconciliation (2026-12-11):** The `keyed-durable` group (#474),
  docs sweep (#475) and report-only APFS evidence (#503) were on `main`. PR
  #496 carried the 0.5.0 version bump and ext4 gate evidence.
- **Validation:**
  - `cargo run -p kindling-bench --release -- --profile standard --only-group keyed-durable`
    meets the gate on ext4.
  - `cargo package --workspace`
  - The scratch crate runs commit, restart and lookup against the packaged
    crates.
  - `cargo test -p kindling-store -p kindling-server --features test-failpoints`
    passes on ubuntu, macOS and Windows at the release commit, shown by a
    manually dispatched run whose head is the release commit.
  - `DRY_RUN=1 scripts/publish.sh`
  - `python3 scripts/check-release-docs.py`
  - Then `scripts/publish.sh`, followed by the post-publish scratch install.
- **Dependencies:** KINTEG-015d (Complete in v0.5.0;
  [archive](../archive/modules/06-downstream-integration-surface.aps.md));
  KINTEG-016 (Complete in v0.5.0, same archive)
- **Repositories:** `eddacraft/kindling`
- **Confidence:** medium
- **Status:** In Progress
