<!-- APS: See https://github.com/eddacraft/anvil-plan-spec for format reference. -->
<!-- Public planning record: no private consumer details or private dependency credentials. -->

# Shared Cryptographic Foundation Adoption

| ID    | Owner  | Status | Reasoning |
| ----- | ------ | ------ | --------- |
| KCRYP | @aneki | Draft  | high      |

**Last reviewed:** 2026-12-12. All items are Draft; review and maintainer
approval are required before promotion. This proposal neither changes the
existing release freeze nor restores the retired intent-event contract.

## Purpose

Use the proposed eddacraft-crypto foundation to support verifiable journal
checkpoints and, where a threat model justifies it, authenticated encryption
of sensitive local data. Keep kindling's public packages independently
buildable and retain local-first capture, deterministic retrieval, existing
record identity, redaction and offline operation.

## Source truth and constraints

- [Data model](../../docs/data-model.md), [architecture](../../docs/architecture.md)
  and current Rust source are authoritative for observation, capsule, summary,
  pin, redaction and storage semantics.
- [KINTENT](./07-intent-capture-events.aps.md) is Blocked on
  [GH-215](https://github.com/eddacraft/kindling/issues/215); the historical
  TypeScript hash-chained intent-event implementation is absent from the
  current Rust product. Do not claim it is present, revive it through this
  programme or use its historical tests as current acceptance.
- [KINTEG](../archive/modules/06-downstream-integration-surface.aps.md), including the
  generic-event contract and spool retention, retains its scope and release
  gates; retrieval performance (PERF-001..004) is Complete in v0.5.0
  ([archive](../archive/modules/10-retrieval-performance.aps.md)).
- kindling's Rust crates ship through crates.io. A new dependency must be
  reproducibly resolvable and publishable without private credentials or a
  private Git dependency; a private reference proof is not a release.
- This is a public plan. Consumer-specific security findings from any private
  product, sensitive samples, real keys and private repository internals are
  not included in this repository or its issues/PRs.

## In Scope

- Maintainer-reviewed threat model and additive record/checkpoint design,
  including forget/redaction and independent trust anchors.
- Bounded classical and PQ signature reference proofs with synthetic fixtures.
- Publicly consumable dependency packaging and approved scoped adoption.
- Optional encrypted payload/spool/export design and implementation only
  where justified, with measured recovery and retention evidence.

## Out of Scope

New cryptographic primitives, parallel shared crypto providers, central
policy/authority services, mandatory network access, signing every
observation, rewriting historical IDs, universal database encryption,
automatic restoration of KINTENT, or changes to ranking, public API,
schema or release eligibility without their normal approval.

## Interfaces

**Depends on:** current Rust-canonical data model, schema and storage
invariants; consumer-approved threat and retention model; scoped immutable
eddacraft-crypto capability receipts. The shared library owns primitive,
profile, format and key-provider correctness; kindling owns journal ordering,
identity, redaction, completeness, trust semantics and release policy.

**Exposes:** opt-in, independently verifiable checkpoint/export evidence
and explicitly scoped confidentiality capabilities after qualification. No
automatic claim of completeness, confidentiality or post-quantum assurance
for existing stores.

## External dependency contract

The `crypto:CRYPTO-NNN` references identify deliverables in the proposed
eddacraft-crypto APS programme. They are not a dependency on a private Git
URL, a mutable branch or an unverified package. Verify the exact upstream
item, immutable package/commit/digest, supported profile/format/target,
provider/features, independent review and explicit limitations before
promotion. If the installed APS version does not resolve external
dependencies, use the recorded receipt as a manual hard gate; never treat
a planning merge as capability delivery.

| External item     | Required handoff                                                                         |
| ----------------- | ---------------------------------------------------------------------------------------- |
| crypto:CRYPTO-002 | Classical compatibility candidate, stable encodings and vetted primitive evidence        |
| crypto:CRYPTO-003 | ML-DSA signature candidate, strict signature/profile policy and interoperability vectors |
| crypto:CRYPTO-005 | Reviewed ML-KEM recipient envelope, only when recipient encryption is required           |
| crypto:CRYPTO-006 | Scoped key/custody capability and lifecycle evidence                                     |
| crypto:CRYPTO-008 | Approved public-consumer package distribution, licensing and clean dependency resolution |
| crypto:CRYPTO-009 | Independently qualified production release for exact adopted scope                       |

Candidate proofs may run in an approved isolated, unpublished workspace with
synthetic data, returning sanitised interoperability evidence. No private
dependency, token, private source material or proof harness requiring
private access may land in public manifests/lockfiles or release artefacts.
CRYPTO-009 consumes the independent proof receipt, so KCRYP-003 must not
wait for CRYPTO-009. KCRYP-004/005 and any public encrypted-data adoption
must wait for CRYPTO-008 and applicable production receipts as specified.
If public distribution is not approved, retain current public product
behaviour; do not vendor private code or create a fork of the primitives.

## Ready Checklist

- [x] Current product boundaries and proposed external handoffs identified.
- [ ] Maintainer accepts threat model, first slice, release/distribution
      implications and any proposed schema/API change.
- [ ] Appropriate discuss-first decisions recorded before implementation.
- [ ] Work items individually promoted after their dependencies are satisfied.

## Work Items

### KCRYP-001: Define journal trust, retention and adoption design

- **Status:** Draft
- **Intent:** Establish a bounded design and threat model independent of shared-library availability.
- **Expected Outcome:** Approved design specifies actual observation/capsule identities, deterministic record bytes, sequence/range/previous checkpoint, scope, schema, external or independently protected trust anchors, verification results for missing/truncated/rolled-back records, and explicit forget/redaction/tombstone semantics. Distinguish commitments from authenticity; avoid retaining reversible digests of low-entropy deleted content, original plaintext or decryption keys just to keep proofs valid. Define migration of legacy unsigned data without retrospective authenticity claims. Agree performance budgets, offline/recovery behaviour, ownership and schema/API compatibility before code.
- **Validation:** `aps lint`; reviewed design and threat model, existing data-model/retention contract walkthrough, approved acceptance fixtures and maintainer decision.
- **Dependencies:** none

### KCRYP-002: Prove classical compatibility in an isolated workspace

- **Status:** Draft
- **Intent:** Verify that the shared foundation is compatible with kindling's Rust and data boundaries.
- **Expected Outcome:** Use a pinned CRYPTO-002 candidate with synthetic observations in an approved unpublished proof workspace; establish exact-byte digest/AEAD/signature compatibility where used, target/MSRV/features and benchmark baselines. Preserve current record IDs, capture ordering, retrieval and redaction. No changes to public dependency manifests or release.
- **Validation:** `cargo test --workspace` in proof workspace; provider known-answer and malformed-input tests, deterministic record fixtures, before/after capture/retrieval/startup and size evidence.
- **Dependencies:** KCRYP-001, crypto:CRYPTO-002

### KCRYP-003: Prove redaction-aware post-quantum checkpoints

- **Status:** Draft
- **Intent:** Supply an independent journal/checkpoint reference proof for shared crypto qualification.
- **Expected Outcome:** Isolated CRYPTO-003 signature candidate proves ordered range, independently authorised key binding and anchor, complete/degraded/removed status, rejection of changed/reordered/truncated/replayed history and downgrade/stripped signatures. Test forget before/after checkpoint, spool retry/idempotence, crash recovery and mixed legacy records; original deleted content is not retained in proof material or derived indexes. Measure realistic segment/manifest sizes rather than sign every event. Return sanitised acceptance evidence upstream; do not assert production capability.
- **Validation:** `cargo test --workspace` in proof workspace; synthetic known-answer, tamper, redaction, rollback, offline verification, replay/recovery and performance tests; independent receipt.
- **Dependencies:** KCRYP-002, crypto:CRYPTO-003

### KCRYP-004: Qualify public package integration

- **Status:** Draft
- **Intent:** Establish a legally and operationally viable public dependency before committing any shared crypto package.
- **Expected Outcome:** CRYPTO-008 supplies approved public-safe package/source distribution, licensing and provenance. Clean anonymous dependency resolution, packaged crate contents, all supported feature/target combinations, MSRV and crates.io publishability verified. Lockfile pins an accessible immutable version; no private credentials, private Git URL or leaked consumer material. A candidate may be tested without enabling it in a released product; no publication permission is implied.
- **Validation:** `cargo metadata --locked`; `cargo test --workspace`; `cargo package --workspace` (use release-runbook package order where needed); clean public CI/package and licence/provenance receipts. Do not actually publish during qualification.
- **Dependencies:** KCRYP-002, crypto:CRYPTO-008

### KCRYP-005: Adopt qualified signed checkpoints

- **Status:** Draft
- **Intent:** Integrate the approved checkpoint capability as an additive, opt-in Rust feature.
- **Expected Outcome:** Review-approved schema/format and migration, producer/verifier and independently anchored checkpoint lifecycle, stable ordering, key rotation/revocation, offline verification and honest legacy/partial/redacted results. Current APIs, clients and existing stores remain compatible; no unverifiable historical trust claim. Pin public CRYPTO-009 signature scope and prove the public package path before release. Maintain append, search and spool budgets and existing freeze/release authority.
- **Validation:** `cargo test --workspace`; `cargo fmt --all -- --check`; `cargo clippy --workspace --all-targets --all-features -- -D warnings`; `cargo test -p kindling-types --features ts-rs` where bindings change; full schema migration, concurrent capture, forget/replay, independent verifier, package and performance receipts.
- **Dependencies:** KCRYP-003, KCRYP-004, crypto:CRYPTO-009

### KCRYP-006: Decide confidentiality and key-recovery scope

- **Status:** Draft
- **Intent:** Classify sensitive persisted/transient data and decide which encryption boundaries are justified.
- **Expected Outcome:** Store-by-store threat model for SQLite/FTS/WAL, observation and capsule content, summaries/pins, derived metadata, spool, exports, backups and temporary files. Compare disk controls, field or envelope protection and database encryption only where necessary; distinguish local/offline protection from recipient-based transport. Specify search, retention/forget, key separation, headless use, rotation, loss/recovery, backup and migration, including residual copies and limitations. Obtain maintainer approval before altering storage or schema.
- **Validation:** `aps lint`; reviewed data-flow/retention design and representative capture/retrieval/restore baselines.
- **Dependencies:** KCRYP-001

### KCRYP-007: Adopt scoped authenticated encryption

- **Status:** Draft
- **Intent:** Introduce encryption only for confidentiality boundaries approved by KCRYP-006.
- **Expected Outcome:** Qualified shared AEAD and key custody, authenticated context/recipient binding and explicit unsupported/error behaviour; use ML-KEM recipient composition only if exports require it. Preserve durable capture and deterministic retrieval, prevent unintentional plaintext spill, verify migration/restore, key loss/rotation, redaction and spool replay; no silent insecure fallback or indiscriminate storage rewrite. Public dependency gate applies to every shipped slice.
- **Validation:** `cargo test --workspace`; `cargo fmt --all -- --check`; `cargo clippy --workspace --all-targets --all-features -- -D warnings`; wrong-key/context/recipient, malformed/tampered envelope, recovery, forget, schema migration and performance/packaging tests.
- **Dependencies:** KCRYP-004, KCRYP-006, crypto:CRYPTO-006, crypto:CRYPTO-009
- **Additional gate:** crypto:CRYPTO-005 and matching production scope if recipient-based ML-KEM is selected. Split independent AEAD-only slices rather than wait for optional KEM capability.

### KCRYP-008: Qualify downstream compatibility and release scope

- **Status:** Draft
- **Intent:** Release only independently accepted capabilities without disturbing existing delivery commitments.
- **Expected Outcome:** Per-capability support/limitations, versioned export/checkpoint metadata and capability negotiation reviewed with downstream consumers; old daemon/client and unsupported-crypto paths behave explicitly and preserve existing operations. Reproducible package and installed-binary/VSIX acceptance, release notes and engineering history reflect actual evidence. Do not advertise pending capabilities, release before the existing KINTEG-015d freeze gate, or require optional encryption to ship an accepted checkpoint feature.
- **Validation:** `cargo test --workspace`; `python3 scripts/check-release-docs.py`; release-runbook package/build/install/interop receipts and maintainer release approval.
- **Dependencies:** KCRYP-004
- **Additional gate:** KCRYP-005 and/or KCRYP-007 completed for exactly the capability released; corresponding qualified CRYPTO-009 receipt and existing release admission gates.

## Delivery sequencing

| Wave | Work                                    | Gate                                                               |
| ---- | --------------------------------------- | ------------------------------------------------------------------ |
| 0    | KCRYP-001, then KCRYP-006 independently | Maintainer-approved design and data classification                 |
| 1    | KCRYP-002 after CRYPTO-002              | Isolated compatibility receipt                                     |
| 2    | KCRYP-003 after CRYPTO-003              | Isolated journal proof supplied for CRYPTO-009                     |
| 3    | KCRYP-004 after CRYPTO-008              | Clean public package distribution                                  |
| 4    | KCRYP-005/007 as separately approved    | Exact scoped CRYPTO-009 release and additional capability receipts |
| 5    | KCRYP-008 per accepted slice            | Existing release and downstream acceptance                         |

A private proof can happen before public package availability, and public
distribution can be deferred without changing kindling's current public
builds. This plan does not approve publication, implementation or changes
to the current release freeze.
