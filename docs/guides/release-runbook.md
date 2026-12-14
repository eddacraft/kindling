# kindling Release Runbook

Purpose: ship kindling safely and consistently across its distribution
channels.

kindling is Rust-canonical. A release is a **GitHub Release** plus a
**crates.io** publish:

1. **GitHub Release:** publishing a Release from a `vX.Y.Z` tag on `main`
   triggers `.github/workflows/release.yml`, which cross-builds the `kindling`
   binary for all 7 targets, attaches the archives and `.sha256` sidecars,
   attaches the editor extension VSIX (`kindling-<version>.vsix` plus its
   `.sha256`), and opens the Homebrew tap PR. The install script
   (`install.sh`) downloads from these assets.
2. **crates.io:** the eight published Rust crates in `crates/` (the engine; `kindling-bench` is `publish = false`). Published
   manually with `scripts/publish.sh` (credential-gated). See
   [crates.io release](#cratesio-release) below.

> **kindling does not publish to npm (D-010).** The packages under `packages/`
> are `private`. The `@eddacraft/*` versions on npm are the retired 0.1.x
> TypeScript engine; deprecate them with `scripts/deprecate.sh` (see
> [npm deprecation](#npm-deprecation)). No release step touches npm.

## Release policy

- **Distribution:** GitHub Release assets (binaries, VSIX), the Homebrew tap
  (`eddacraft/homebrew-tap`, fed from the Release assets), and crates.io.
- **Trigger:** GitHub Release published from a tag on `main` (drives
  `release.yml`; the crates.io publish is run by the maintainer).
- **Workflow source of truth:** `.github/workflows/release.yml` (binaries, VSIX,
  Homebrew tap PR), `scripts/publish.sh` (crates.io).
- **Version source of truth:** the Rust workspace version in the root
  `Cargo.toml` for the crates and the binary. The VSIX takes its version from
  `packages/kindling-adapter-vscode/package.json`, and `release.yml` fails if
  that does not match the release tag.

> Keep the crates in lockstep with each other (one workspace version) and keep
> the root `package.json` and `packages/*/package.json` versions in lockstep
> with the crates, so the VSIX version matches the tag.

See the [branching strategy](branching-strategy.md) for the branch model that
this runbook assumes.

## Generic-event release gates

v0.5.0 (12 December 2026) used these gates. Keep them for later minors that
change the keyed generic-event contract. The evidence preflight below checks
local evidence shape, freshness and candidate binding only. It does not
authenticate a human, establish release clearance, or authorize tagging,
release creation or publication. The owner must authorize the exact candidate
SHA and version before those steps.

The [KINTEG-015 release plan](../../plans/archive/modules/06-downstream-integration-surface.aps.md#kinteg-015e-release-prep-and-050-publication)
requires the complete `generic-event@1` capability, including KINTEG-015c and
KINTEG-015d, before releasing from `main`. Check the release commit against
that plan before promoting the `Unreleased` notes or cutting the tag. For
0.5.0, the post-publish crates.io keyed round-trip is recorded in the
[KINTEG-015e receipt](../../plans/archive/reviews/post-merge/kinteg-015e-post-publish-roundtrip.md);
use it as the template for later releases.

- Record the ext4 performance gate and the APFS benchmark report in
  `ENGINEERING-HISTORY.md`. Produce the APFS report at the exact candidate
  SHA with the [APFS benchmark report workflow](apfs-benchmark.md); it is
  report-only and hosted results are not power-loss proof. Run the crash
  suite with `test-failpoints`.
- Package the workspace and run the commit, restart and lookup round-trip
  against the packaged crates before publication. Repeat the round-trip after
  installing from crates.io.
- Check the [documentation and upgrade notes](../../plans/specs/2026-11-18-generic-event-keyed-append-design.md#documentation-and-release-notes)
  against the completed capability, including daemon restart, bundle
  compatibility and the macOS durability caveat.

## 1. Preflight (required)

Run from the repo root with a clean working tree on the latest `main`:

```bash
git switch main && git pull --ff-only origin main

# Rust (engine)
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo build --release
cargo test
scripts/sync-vendored-schema.sh   # CI fails on schema drift

# TypeScript (thin client, adapters, editor extension)
pnpm install --frozen-lockfile
pnpm run build
pnpm run type-check
pnpm run lint
pnpm run test
pnpm --filter @eddacraft/kindling-adapter-vscode run package -- --out /tmp/kindling-vsix
```

All checks must pass. If any fails, stop and fix on a branch targeting `main`
before continuing.

Sanity assertions before promoting:

- Root `Cargo.toml` workspace version matches the tag you intend to push.
- `packages/kindling-adapter-vscode/package.json` version matches the same tag
  (the VSIX is named from it).
- `CHANGELOG.md` has user-facing notes for this release and
  `ENGINEERING-HISTORY.md` has the matching technical history.
- `python3 scripts/check-release-docs.py --release-version X.Y.Z` succeeds.
- If Claude Code hooks or commands changed, check the matching plugin versions
  in `.claude-plugin/marketplace.json` and
  `plugins/kindling-claude-code/.claude-plugin/plugin.json`. Verify the plugin
  upgrade with the candidate binary. For v0.5.0, exercise `SessionEnd` and
  compaction or resume using the installed plugin.
- README install instructions (the install script, `cargo install eddacraft-kindling`, Homebrew) still work.
- Compare the hosted [CLI reference](https://docs.eddacraft.ai/kindling/reference/cli)
  and [installation guide](https://docs.eddacraft.ai/kindling/quickstart/install)
  with the release candidate. Coordinate the hosted documentation update with
  publication so its commands, defaults and upgrade steps match the downloadable binary.

### Evidence preflight (read-only)

Run the evidence preflight from a clean checkout of the exact release
candidate. The candidate is a full 40-character lowercase commit SHA, never a
branch, tag, PR number or abbreviated SHA:

```bash
git switch --detach <candidate-sha>
node scripts/release.mjs preflight \
  --candidate /external/release-evidence/<candidate-sha>-candidate.json \
  --evidence /external/release-evidence/<candidate-sha>-evidence.json
```

Create `release-candidate.json` outside the worktree:

```json
{
  "schema_version": 1,
  "candidate_sha": "<40 lowercase hex>",
  "version": "0.5.0"
}
```

`schema_version` must be the JSON integer exactly `1`; `true`, `1.0`,
`1e0`, `"1"`, and every other value fail. Duplicate JSON keys are rejected in
the candidate, evidence, and every package/plugin manifest read, including
escaped-equivalent keys at every nesting level. The default command is
`node scripts/release.mjs`; `--help` succeeds without a
candidate. Missing or malformed files fail with an actionable message.

The preflight is dependency-free Node ESM (`scripts/release.mjs`, Node >=24
from `package.json` engines/`.nvmrc`). It does not invoke Python. The
unrelated release-document and APFS benchmark checks remain Python.

Retain both JSON files **outside the worktree**. A manifest that names the
final candidate commit cannot be committed inside that same commit without
changing its SHA; external storage avoids final-commit self-reference and
keeps human-ledger references out of the candidate history. The preflight:

- verifies `HEAD` equals `candidate_sha` and the tracked tree is clean;
- verifies the workspace `Cargo.toml` and every `package.json` version
  matches `version`, including the VSIX manifest;
- validates the required evidence records below, each bound to the same full
  candidate SHA and version, plus `candidate_build` when that optional record
  is present;
- reports `built`, `qualified`, `published` and `verified` separately.
  Only `built` and `qualified` are described by this preflight;
  `published` and `verified` are always `manual/unimplemented`.

It is read-only. It does not run builds, tests, installs, network fetches,
publication, cleanup, `scripts/capture-release-evidence.sh`, or any command
stored in evidence. Its only subprocesses are fixed read-only `git rev-parse` and `git status`
metadata checks with `GIT_OPTIONAL_LOCKS=0`, so they do not take optional
index locks; evidence fields are data, never shell. It does not contact
GitHub, crates.io or a hosted documentation site, and it does not infer
security acceptance or release authorization from green checks. It never
runs the recorded local checks or the publish dry-run.

#### Evidence records

The evidence file has this envelope:

```json
{
  "schema_version": 1,
  "candidate_sha": "<same 40 lowercase hex>",
  "version": "0.5.0",
  "records": { "...": {} }
}
```

Every record repeats `candidate_sha` and `version`; a record for another
candidate, or one with a missing field, fails closed. Workflow-run records
also carry `repository: "eddacraft/kindling"`, `event:
"workflow_dispatch"`, a positive integer `run_id`, the matching
`https://github.com/eddacraft/kindling/actions/runs/<run_id>` `run_url`,
`conclusion: "success"`, and `observed_at`. The failpoint and candidate-build
records additionally carry `head_sha` equal to the candidate.

| Record                       | Kind      | Required content                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| ---------------------------- | --------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `candidate_build` (optional) | external  | `.github/workflows/release.yml`; `artifacts_only: true`; `targets` with every one of the seven release targets set to `success`. This is the manual rehearsal build, not a Release upload. Omit it when no rehearsal record is being kept; a present malformed record fails closed.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `ext4_gate`                  | immutable | `recorded_at`, `evidence_ref`, the audited `command` (never executed), `filesystem: "ext4"`, `durability_measured: true`, `outcome: "pass"`, `runs: 5`, and `median_p95_us` for `ordinary-append-mixed` and `keyed-append-replay`, both below 1000. APFS/tmpfs or a failed/unmeasured gate does not qualify.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `local_checks`               | immutable | `recorded_at`, `evidence_ref`, and `checks` all `pass` for `cargo_fmt`, `cargo_clippy`, `cargo_build`, `cargo_test`, `schema_sync`, `pnpm_build`, `pnpm_type_check`, `pnpm_lint`, `pnpm_test`, `vsix_package`, `release_docs`. These are the existing section 1 commands; preflight only records their reported outcome and never executes them.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `apfs_report`                | external  | `.github/workflows/apfs-benchmark.yml`; full `workflow_sha`; controller `workflow_ref: "refs/heads/main"` (GitHub's full `workflow_ref` form `eddacraft/kindling/.github/workflows/apfs-benchmark.yml@refs/heads/main` is accepted for the same ref; or a `controller_evidence` object with an immutable `ref` — full 40-hex or `refs/tags/...` — equal to `workflow_ref`, human `approved_by`, and a protected approval `reference`); `candidate_checkout_clean: true`, `report_valid: true`, `filesystem: "apfs"`, `durability_measured: true`, `run_count: 5`, `outcome: "not-applicable"`, `power_loss_proof: false`. The report must be for the exact candidate input. It is report-only: never an APFS threshold or a substitute for the ext4 gate. A local ref string cannot independently prove trusted controller provenance; that remains human evidence. Candidate binding stays the exact `candidate_sha`; optional `candidate_ref` must be non-placeholder and distinct from the controller ref. |
| `packaged_crates_roundtrip`  | immutable | `recorded_at`, `evidence_ref`, a distinct non-placeholder `roundtrip_ref` for the scratch-crate commit/restart/lookup transcript, `outcome: "pass"`, `crate_source: "packaged"`, all eight published crates, and `checks.package`, `commit`, `restart`, `lookup` all `pass`. The scratch crate must use `target/package`/a local registry, not workspace paths. A package list alone is not a round-trip.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `publish_preflight`          | immutable | `recorded_at`, `evidence_ref`, audit-only `command: "DRY_RUN=1 scripts/publish.sh"` (never executed), top-level `outcome: "pass"`, and `crates` with every one of the eight published crates recording `outcome: "pass"`. The command runs one `cargo publish --dry-run --workspace --exclude kindling-bench` on the pinned Cargo, covering all eight publishable crates and excluding the private benchmark harness. The dry-run does not publish or sleep, and every Cargo failure is a failed dry-run. It is candidate-bound immutable evidence: any candidate SHA/version change invalidates it, so rerun it on the new candidate. Its success is not a crates.io publication, a post-publish receipt, or release authorization. A blocked outcome (for example `reason: "missing-package"`) or a failure is not passed and blocks qualification; prerequisite resolution is manual, then rerun the dry-run and record new evidence.                                                                      |
| `failpoint_matrix`           | external  | `.github/workflows/failpoints.yml`; `head_sha` equal to the final candidate; `jobs.ubuntu`, `jobs.macos` and `jobs.windows-tcp` each with `conclusion: "success"` and `skipped: false`. The workflow's own job names (`failpoints (ubuntu-latest)`, `failpoints (macos-latest)`, `failpoints (windows tcp)`) are accepted. A push run, a partial matrix, or a skipped job fails.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `plugin_upgrade`             | immutable | `recorded_at`, `evidence_ref`, `binary_version` equal to the candidate, `plugin_version` and `marketplace_version` matching the two plugin manifests, and `checks.plugin_upgrade`, `session_end`, `compaction_or_resume` all `pass` with the candidate binary and installed plugin.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `docs_qualification`         | external  | `observed_at`, `checked_by`, `evidence_ref`, and `checks` all `pass` for `release_docs`, `upgrade_notes`, `daemon_restart`, `bundle_compatibility`, `macos_durability_caveat`, `hosted_cli_reference`, `hosted_install_guide`, `readme_install`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `security_acceptance`        | external  | `accepted_at`, the human `accepted_by`, a non-placeholder `reference` to the protected human acceptance ledger, `decision: "accepted"`, and a `dispositions` object with an explicit human entry for every GHSA and review topic listed below. A top-level hold/reject/missing decision or any hold/reject/missing disposition blocks.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `owner_authorization`        | external  | `authorized_at`, `authorized_by: "maintainer"`, `decision: "authorized"` (or `"hold"`), and a non-placeholder `reference` to the protected owner-authorization record. Placeholder references (`tbd`, `ci`, `none`, and the other placeholder names) fail exactly as they do for security acceptance. A `hold` (with optional `hold_reason`) blocks the release; authorization cannot be delegated to automation or another person.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |

#### Security acceptance scope

`security_acceptance.dispositions` must contain an entry for each of these
data-only advisory identifiers and review topics:

- `GHSA-jx2j-p2x6-3fwr`, `GHSA-r2h2-m43q-j62x`,
  `GHSA-cm97-gg6r-7v24`, `GHSA-5qfw-p5w5-5j9c`;
- `url_redaction`, `shell_assignment_redaction`, `capture_truncation`,
  `windows_path_acl`, `credential_cleanup_ownership`, and
  `default_backlog_upgrade_transitions`.

Each entry records only an explicit human decision:

```json
{
  "disposition": "accepted",
  "decided_by": "Human Name",
  "rationale": "Explicit human rationale",
  "reference": "https://example.invalid/protected-ledger/entry#scope-item"
}
```

`disposition` must be `accepted`, `remediated`, or `not-applicable`; `hold`,
`reject`/`rejected`, an unknown value, or a missing entry blocks the release.
`decided_by`, `rationale`, and `reference` must all be explicit and
non-placeholder. References are data-only pointers to the protected human
ledger: do not embed advisory details, actual advisory verdicts, exploit
steps, probe output, secrets, or command material. The preflight performs no
advisory lookup and executes no probe. It records that a human supplied an
explicit disposition; it does not authenticate that human's identity or
independently verify the review.

Disposition entries inherit `candidate_sha`, `version`, and `accepted_at`
freshness from the enclosing `security_acceptance` record; do not repeat
those bindings per entry. The enclosing record must itself match the
candidate.

The seven build targets are `x86_64-unknown-linux-gnu`,
`aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-musl`,
`aarch64-unknown-linux-musl`, `x86_64-apple-darwin`,
`aarch64-apple-darwin` and `x86_64-pc-windows-gnu`. The eight crates are
`kindling-types`, `kindling-store`, `kindling-provider`,
`kindling-service`, `kindling-server`, `kindling-client`,
`kindling-runtime` and `eddacraft-kindling`.

#### Freshness contract

- **Immutable test evidence** (`ext4_gate`, `local_checks`,
  `packaged_crates_roundtrip`, `publish_preflight`, `plugin_upgrade`)
  requires a valid `recorded_at` but has no wall-clock expiry: a test run is
  a fact about the exact candidate SHA and version. It becomes invalid when
  the candidate changes. Do not copy it to a new candidate.
- **External observations** (`candidate_build`, `apfs_report`,
  `failpoint_matrix`, `docs_qualification`, `security_acceptance`,
  `owner_authorization`) require their observation timestamp to be at most 7
  days old. **Seven days is the proposed configurable default for this
  process hardening, not a previously ratified freshness policy.** Change it
  explicitly with `--max-observation-age-days 1..365`; do not silently age
  evidence. Re-observe the same run/report and update the timestamp only if it
  is still valid for the same candidate. Timestamps more than 5 minutes in the
  future are rejected.
- These checks establish only reported local structure, freshness and
  candidate binding, not independently observed truth, a human statement, a
  CI result, security acceptance authenticity, or authorization. A stale,
  missing, skipped, failed, foreign or wrong-candidate record fails closed.

#### Built, qualified, published, verified

| Stage     | Meaning                                                                                                                                 | Status in `release.mjs`                                                                                                                                                                                                                                            |
| --------- | --------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Built     | A manual `release.yml` `workflow_dispatch` rehearsal completed all seven targets at the candidate and produced workflow artifacts only. | Checked by optional `candidate_build`; `built=not-recorded` when omitted, which does not block qualification. A valid build record is reported independently of unrelated record failures. Invalid candidate identity prevents `built=yes`. No Release upload.     |
| Qualified | Every required pre-publish record is present, fresh and bound to this candidate.                                                        | A structural local-evidence result only (`evidence_status=structurally-valid-unverified`). It is not independently observed truth, human identity proof, security acceptance authenticity, or release authorization. It does not authorize or perform publication. |
| Published | The human maintainer tagged and published the channels below after candidate-specific owner authorization.                              | Manual/unimplemented; not checked by preflight.                                                                                                                                                                                                                    |
| Verified  | Independent post-publish observation confirms the public channels and clean installs.                                                   | Manual/unimplemented; no verify subcommand exists.                                                                                                                                                                                                                 |

Human output starts with `EVIDENCE STRUCTURALLY VALID / UNVERIFIED` (or
`STRUCTURALLY INVALID / UNVERIFIED`) and the JSON result carries
`evidence_status` plus `verification: "unverified"`. A zero exit status
means only that the local evidence passed the structural checks. It is not
release clearance. Owner authorization of the exact candidate is still
required before tag, release creation or publication.

Publication channels:

1. **GitHub Release:** an annotated `vX.Y.Z` tag on `main` and a published
   Release trigger `release.yml`, which attaches the seven archives and
   `.sha256` sidecars, the VSIX and its `.sha256`, and opens the Homebrew
   tap PR. `install.sh` downloads these assets. The VSIX is not published to
   a marketplace.
2. **crates.io:** the maintainer runs `scripts/publish.sh` in topological
   order (`kindling-types` through `eddacraft-kindling`). It is
   credential-gated and pauses for indexing. It has no checkpoint, skip, or
   automatic resume behavior: after a partial failure the maintainer must
   resume manually from the failed crate; rerunning the script starts again
   at the first crate. crates.io does not allow the same version to be
   republished.
3. **Homebrew:** merge the `eddacraft/homebrew-tap` PR after the Release
   assets exist, then verify `brew install eddacraft/tap/kindling`.

There is no npm publication (D-010).

**Post-publish receipts and clean installs.** Independently observe the
published channels from a clean environment, not the build host, and record a
resumable receipt per channel/crate: `channel`, `version`,
`candidate_sha`, artifact or crate name, `sha256`, receipt URL,
`observed_at`, and result. Verification can resume from the last incomplete
receipt without republishing; a missing, mismatched, stale or partial receipt
is not verified. Repeat the keyed commit/restart/lookup round-trip against the
crates installed from crates.io (separate from the pre-publish packaged
round-trip), then check a clean `install.sh` install, a Homebrew install, and
the downloaded VSIX's version in a clean editor profile. `release.mjs` does
not read or enforce these receipts yet; they are manual evidence for the
`verified` stage. The pre-publish `publish_preflight` dry-run is not one of
these receipts and cannot substitute for them.

There is deliberately no publish or verify subcommand and no enforcement
integration with `publish.sh` or the workflows. `publish.sh` remains the
credential-gated manual publication path; preflight does not call it.

## 2. Stabilise the release

All day-to-day work lands on `main` through PRs. For small, low-risk releases,
release directly from `main`. For anything larger, cut a short-lived
`release/*` branch from `main` and do stabilisation there.

### Option A: direct release (small releases)

Use this when the change set is small, reviewable, and already stable on `main`.

1. Ensure `main` is green on CI.
2. Ensure the version bump, changelog and engineering history are merged to `main`.
3. Tag and create the GitHub Release.

### Option B: stabilise on `release/*` (non-trivial releases)

Use this when you want a short hardening window for packaging, docs, final bug
fixes, or release validation.

1. Ensure `main` is green.
2. Create `release/x.y.z` from `main`.
3. Allow only release hardening on the release branch (version bumps,
   changelog, packaging, docs, last-mile fixes).
4. Open a PR from `release/x.y.z` to `main`.
5. Once the release gate passes, merge the PR.

```bash
git switch main && git pull --ff-only origin main
git switch -c release/x.y.z
git push -u origin release/x.y.z

gh pr create --base main --head release/x.y.z --title "release: vX.Y.Z" \
  --body "Promote release/x.y.z to main for release vX.Y.Z"
```

## 3. Bump versions

Do version bumps on a release-prep branch targeting `main`.

1. Bump the workspace version in the root `Cargo.toml` (and the intra-workspace
   `version = "..."` dependency pins), then refresh `Cargo.lock`.
2. Bump root `package.json` and every `packages/*/package.json` to the same
   value (the VSIX version comes from the editor extension's manifest).
3. Promote the `Unreleased` sections in `CHANGELOG.md` and
   `ENGINEERING-HISTORY.md` to the same version/date, leaving fresh `Unreleased`
   headings in both. Run `python3 scripts/check-release-docs.py --release-version X.Y.Z`.
4. Update README install snippets if any pin a version.
5. Commit on the release-prep branch:

   ```bash
   git add Cargo.toml Cargo.lock crates/*/Cargo.toml package.json packages/*/package.json CHANGELOG.md ENGINEERING-HISTORY.md README.md
   git commit -m "chore(release): prepare vX.Y.Z"
   ```

6. Merge the release-prep branch to `main`, or include the bump on the active
   `release/*` branch.

## 4. Tag and create the GitHub Release

After the release-prep PR or `release/* → main` PR is merged:

**Candidate-specific owner gate (manual, required).** Before any tag,
release-creation, or publication command in this runbook, the owner must
authorize the **exact full candidate SHA and version** in the protected owner
ledger. Confirm the owner reference names the same `candidate_sha` and
`version` as the external candidate file. A different commit or version
requires new authorization. Do not infer this gate from green preflight
output, CI, or another maintainer.

```bash
git switch main && git pull --ff-only origin main
git tag -a vX.Y.Z -m "vX.Y.Z"
git push origin vX.Y.Z
```

Then create the GitHub Release:

```bash
python3 scripts/check-release-docs.py --release-version X.Y.Z \
  --notes-version X.Y.Z --notes-output /tmp/kindling-release-notes.md &&
gh release create vX.Y.Z \
  --title "vX.Y.Z" \
  --notes-file /tmp/kindling-release-notes.md \
  --target main
```

Publishing the GitHub Release triggers `release.yml`, which:

1. Cross-builds the 7 targets and smoke-tests them (exec on Linux, format check
   for macOS and Windows).
2. Attaches every archive and `.sha256` sidecar to the Release.
3. Packages the VSIX, checks its version matches the tag, and attaches it with
   its `.sha256`.
4. Opens a PR in `eddacraft/homebrew-tap` with the regenerated formula
   (requires the `HOMEBREW_TAP_TOKEN` secret).

Monitor the workflow until it completes:

```bash
gh run watch
```

## 5. Verify the release

- The GitHub Release lists the 7 archives, their `.sha256` sidecars, and
  `kindling-X.Y.Z.vsix` with its `.sha256`.
- `curl -fsSL https://raw.githubusercontent.com/eddacraft/kindling/main/install.sh | sh`
  installs the new binary; `kindling --version` matches.
- The Homebrew tap PR is open; merge it, then `brew install eddacraft/tap/kindling`
  installs the new version.

## crates.io release

The Rust crates are published to crates.io by the maintainer with
`scripts/publish.sh`. This step is **credential-gated** and is not run by CI.

Prerequisites:

- A crates.io account and API token: `printf '%s' "$TOKEN" | cargo login` (token
  is read from stdin; `cargo login <token>` is deprecated), or set
  `CARGO_REGISTRY_TOKEN`.
- A clean, committed tree on the release commit/tag.
- `scripts/sync-vendored-schema.sh` already run (CI enforces no drift).
- No yanked crates.io versions in `Cargo.lock`. Both modes of
  `scripts/publish.sh` run `node scripts/check-yanked.mjs` first, which reads
  every crates.io package in the lockfile from the sparse index and stops the
  run if any pinned version is yanked or can't be confirmed (GH-584). It needs
  Node.js and network access to `index.crates.io`; there is no override. Fix a
  failure with `cargo update -p <crate>` and commit the lockfile before cutting
  the candidate. The 0.5.0 lockfile shipped four yanked versions this way.
- **Candidate-specific owner authorization:** the owner has authorized the
  exact full candidate SHA/version in the protected owner ledger. The manual
  dry-run may be used to gather `publish_preflight` evidence before
  authorization; it is not owner approval. Do not run the real
  `scripts/publish.sh` until this gate and the GitHub Release gate are
  satisfied.

crates.io requires each crate's dependencies to be published first, so the
script publishes in topological order (leaves first, the `kindling` binary
last): `kindling-types` → `kindling-store` → `kindling-provider` →
`kindling-service` → `kindling-server` → `kindling-client` → `kindling-runtime` →
`eddacraft-kindling`.
`kindling-client` carries a versioned dev-dependency on `kindling-server`, so the
server must already be on crates.io when the client publishes — this is why the
server precedes the client (the order encoded in `scripts/publish.sh`).

```bash
# Whole-workspace dry run: all eight publishable crates, excluding the
# private kindling-bench harness. One cargo invocation; no publish, no sleep.
DRY_RUN=1 scripts/publish.sh

# Real publish (pauses between crates so crates.io can index each one)
scripts/publish.sh
```

Notes:

- `DRY_RUN=1` runs `cargo publish --dry-run --workspace --exclude
  kindling-bench`. The workspace form is the supported Cargo 1.100.1 path:
  per-crate dry-runs can fail to select an unpublished workspace dependency
  even when the publishable workspace packages correctly. The private
  `kindling-bench` crate is excluded; the eight publishable crates are
  covered together. Any Cargo failure, including a dependency-resolution,
  missing-package, network, authentication, or packaging error, fails the
  dry-run. Output is not pattern-matched into success.
- A successful dry-run is not a published crate and does not create a
  post-publish receipt. Record its result in the candidate-bound
  `publish_preflight` evidence, then record real channel receipts separately
  after the credential-gated publish. A candidate SHA/version change
  requires new dry-run evidence. `cargo package --list -p <crate>` remains
  useful packaging diagnostics, but a package list alone does not satisfy
  `packaged_crates_roundtrip`.
- If a publish fails partway, wait for indexing and resume manually from
  the failed crate: run `cargo publish -p <failed-crate>` for that crate and
  then each later crate in the documented order. Do not rerun the whole
  `scripts/publish.sh` expecting it to skip already-published crates; it has
  no checkpoint or skip behavior and starts again at `kindling-types`.
  crates.io does not allow republishing the same version — bump the workspace
  version and re-release the full set if needed.

Verify:

- `cargo search kindling` (or the crate page) shows the new version.
- `cargo install eddacraft-kindling` installs the new binary; `kindling --version` matches.

## npm deprecation

kindling no longer publishes to npm, but the retired 0.1.x packages are still
on the registry. `scripts/deprecate.sh` attaches a deprecation notice that
points users at the binary install. It needs an npm login with publish rights
on the `@eddacraft` scope and is run once by the maintainer, not by CI:

```bash
DRY_RUN=1 scripts/deprecate.sh npm-channel   # preview
scripts/deprecate.sh npm-channel             # @eddacraft/kindling + OpenCode/PocketFlow adapters
scripts/deprecate.sh retired-ts              # re-point the PORT-020 notices (optional)
```

Deprecation is reversible (`npm deprecate '<pkg>@*' ''`) and does not
unpublish anything.

## Hotfix flow

If a critical bug is discovered on a published version:

1. Branch `hotfix/<slug>` from `main` (or the active `release/*` if one
   exists).
2. Land the fix and bump the patch version.
3. PR `hotfix/* → main`. Merge after CI passes.
4. Tag `vX.Y.Z+1` on `main`, create the GitHub Release (`release.yml` handles
   the assets and the tap PR), then run `scripts/publish.sh` for crates.io.

## Rehearsing the release build

You can run the cross-build without releasing:

```bash
gh workflow run release.yml
```

A `workflow_dispatch` run builds all 7 targets as workflow artefacts; it does
not upload to a Release, package the VSIX or open a tap PR. Package the VSIX
locally with the preflight command above.

## Troubleshooting

- **VSIX version mismatch:** `release.yml` fails the `package-vsix` job when
  `kindling-<tag>.vsix` is not produced. Bump
  `packages/kindling-adapter-vscode/package.json` on `main` and re-release.
- **Homebrew tap PR missing:** check the `HOMEBREW_TAP_TOKEN` secret, or run
  `./scripts/generate-homebrew-formula.sh vX.Y.Z --sync-tap` manually.
- **Partial crates.io publish:** see the crates.io notes above.

## Related Docs

- [Branching Strategy](branching-strategy.md)
- [Worktree Policy](worktree-policy.md)
- [Distribution channels](../../packaging/README.md)

### Release documentation

See [Engineering History](../../ENGINEERING-HISTORY.md) for technical
implementation and release evidence; see [Changelog](../../CHANGELOG.md) for
customer- and integrator-facing release notes. Do not publish internal-only
engineering entries as user-facing GitHub Release notes.
