# APFS benchmark report workflow

## Purpose

`.github/workflows/apfs-benchmark.yml` produces a reproducible, report-only
`keyed-durable` benchmark on a genuine APFS data directory at an exact
immutable candidate SHA. It exists so release preparation can satisfy the
KINTEG-015e APFS report requirement on a clean hosted macOS runner without
checking out or executing a contributor-controlled ref on a maintainer's
machine.

It does not create an APFS performance gate. It does not prove power-loss
durability. It does not merge, tag, release, publish, or write to the
repository.

## Availability and dispatch

GitHub only offers a `workflow_dispatch` workflow after the workflow file is
present on the repository's default branch. Adding it in a PR does not make it
dispatchable from that PR, and no APFS result is claimed until a real run has
completed and its artifacts have been inspected.

After the workflow is on `main`, dispatch it manually from the Actions tab with
`candidate_sha` set to the exact 40-character lowercase commit SHA. The input is
an immutable commit, not a branch, tag, PR number, or version. The workflow
rejects anything except `^[0-9a-f]{40}$`.

Do not dispatch a candidate that is not publicly fetchable at that exact SHA.
The candidate job fetches `https://github.com/<owner>/<repo>.git` without
credentials and requires the resulting detached checkout's `HEAD` and clean
status to match the input.

## What runs

The `benchmark` job runs on `macos-latest`:

1. Checks out the **workflow revision** (`github.sha`) into `controller` with
   `persist-credentials: false`. This is the trusted controller.
2. Installs the repository's Rust toolchain, then runs
   `scripts/apfs_benchmark.py prepare`. That helper:
   - creates a fresh 0711 work root under world-traversable `/private/tmp`
     (not `$RUNNER_TEMP`, which is under the mode-0700 runner home), copies the
     installed toolchain into a runner-owned read-only `toolchain` directory
     there, and creates a new empty data directory inside the work root;
   - proves the actual directory is APFS with `/bin/df -P`, the df device, and
     `/usr/sbin/diskutil info -plist <device>` (personality/type, mount point,
     and `st_dev` agreement), failing closed on any mismatch; the checks accept
     APFS firmlink real paths by device identity but still reject symlinked
     path components;
   - fetches and checks out the exact candidate without credentials;
   - records candidate/workflow SHAs, controller head, host/toolchain,
     filesystem evidence, isolation probe diagnostics, and the exact
     build/benchmark commands.
3. Uploads that pre-candidate evidence before any candidate code runs.
4. Builds with `cargo build --locked --release -p kindling-bench --bin
   kindling-bench`, capturing stdout, stderr, and the exit status.
5. Runs the candidate-supported command with locked dependencies:

   ```sh
   cargo run --locked --release -p kindling-bench --bin kindling-bench -- \
     --profile standard --only-group keyed-durable --runs 5 \
     --data-dir <verified fresh APFS directory> --pretty
   ```

   It captures complete stdout, stderr, and exit status, plus a second
   df/diskutil check of the same data directory. All five runs are retained.

The `report` job runs on a fresh `macos-latest` runner with a fresh checkout of
the workflow revision. It downloads only the fixed-name artifacts, validates
the current `kindling-bench --runs` JSON schema and the APFS/durability
invariants, and renders the report. Candidate-provided helpers are never
invoked.

## Trust boundary

- The candidate is untrusted. It is not checked out on a maintainer machine by
  this workflow, and it is never fetched with `actions/checkout` credentials.
- The candidate job has `contents: read` only. There are no secret inputs,
  `pull_request_target`, PR triggers, cache restore/save, or candidate-controlled
  workflow inputs beyond the validated 40-hex SHA.
- Candidate execution receives a minimal environment: no `GITHUB_*`,
  `ACTIONS_*`, runtime token, cloud credential, or checkout token variables;
  empty `HOME`/`CARGO_HOME`; no global/system git config; and a `PATH` that
  starts with the read-only toolchain copy and excludes candidate helpers and
  runner-home paths. The build and benchmark steps also clear Actions,
  GitHub, cloud, and package-registry variables from their shell before
  launching the controller.
- The candidate runs as the unprivileged `nobody` user through `sudo -n`.
  Only its home, Cargo home/target, temp directory, and the fresh data
  directory are writable. The controller checkout, the runner's original
  toolchain, Actions cache, runner command files, and runner process
  environments stay owned by the runner user, so the candidate cannot replace
  the controller, write command files, inject `NODE_OPTIONS` into a later
  action, or read a runner token from another uid's environment. Because a
  GitHub-hosted macOS runner home is mode 0700, the work root and the
  candidate's read-only toolchain copy live under `/private/tmp`; the candidate
  never traverses `/Users/runner` or the runner-owned cargo/rustup paths. The
  copied toolchain is read-only and rustup auto-install and update checks are
  disabled, so a candidate must use the toolchain the workflow preinstalls.
  Candidate processes are started in their own process group and get
  best-effort cleanup; the cleanup helper runs with an empty environment and
  `/` as its cwd. A process that escapes the group still cannot write
  runner-owned files.
- Candidate stdout/stderr are redirected to regular files. They are never
  printed to the Actions log and are never written to the runner's command
  environment, output, summary, or path files. Staging copies only fixed
  regular files and does not follow symlinks.
- The report job is a separate VM and a fresh controller checkout. It treats
  every downloaded artifact as untrusted evidence: it validates SHAs, schema,
  run count, command shape, filesystem evidence, finite numbers, and
  durability fields before rendering anything.
- The step summary contains only fixed labels, validated 40-hex SHAs, and
  validated numbers. The detailed report is an artifact, not a privileged
  channel. Raw artifacts must never be executed or pasted into an Actions
  command file.

## Report contents and interpretation

For every one of the five runs the report records:

- `ordinary-append-mixed` p99, p95, max, and sample count;
- `keyed-append-replay` p95 and the gate checks' run values;
- `durability.filesystem`, `synchronous`, `fullfsync`,
  `checkpointFullfsync`, and `durabilityMeasured`;
- host, toolchain, filesystem/device, command, candidate SHA, and workflow
  SHA.

The expected gate outcome on APFS is `not-applicable`. The 1 ms p95 budget is
an **ext4** release gate; the report must not be used to invent an APFS
threshold. Ordinary p99 is deliberately surfaced because
`checkpoint_fullfsync` can dominate tail latency even when a median looks
healthy. Keep all runs, including unfavourable ones.

A `valid` report is candidate-asserted, internally consistent evidence. The
benchmark process is candidate-controlled, so schema/provenance checks cannot
prove that the exact code ran or that the numbers were measured honestly; a
malicious candidate can replay or fabricate JSON. The report is not an
independent measurement.

macOS `F_FULLFSYNC` semantics and GitHub-hosted macOS virtualized/shared
storage do not establish physical power-loss durability. The report is not a
power-loss test, not bare-metal APFS evidence, and not a substitute for the
ext4 gate. Process-crash failpoint results are also not power-loss evidence.

## Validation

Focused tests run with the repository's script tests:

```sh
python3 -m unittest discover -s scripts -p 'test_*.py' -v
```

They cover the five-run schema and durability invariants, mocked
df/diskutil APFS acceptance and fail-closed cases, credential stripping,
runner-home path exclusion, world-traversable work-root creation, read-only
toolchain copies, captured isolation probe diagnostics, hostile
`::`/command output exclusion, symlink-safe artifact staging, exact locked
command construction, and static workflow policy (manual macOS only,
least permissions, pinned actions, no cache, no command-file writes).

When a hosted run is used for release preparation, record the run URL,
candidate and workflow SHAs, host/toolchain/filesystem evidence, and all five
runs' results in `ENGINEERING-HISTORY.md`. Do not record a number that was not
produced by the run.
