# kindling benchmarks

This crate measures the public workloads that can affect an integration using
kindling as a bundled local service. It is private (`publish = false`) and adds
no dependencies to the shipped client, runtime, or daemon.

The suite covers:

- fresh bundled-daemon startup;
- direct SQLite/service writes as the no-transport baseline;
- warm and deduplicated daemon writes through the durable spool wrapper;
- concurrent daemon writers;
- one-page and exhaustive keyset-paginated reads;
- ranked full-text retrieval;
- unavailable-daemon spool writes and replay;
- keyed durable generic-event appends beside ordinary appends, with the
  filesystem and sync mode they ran under (`keyed-durable`);
- process CPU, RSS, threads, file descriptors, physical I/O counters, database
  growth, and spool growth.

Benchmark names describe kindling behavior rather than any downstream product.

## Statistical benchmarks

Run the Criterion suite in release mode:

```bash
cargo bench -p kindling-bench --bench workloads
```

Filter to one workload when iterating:

```bash
cargo bench -p kindling-bench --bench workloads -- daemon/list-full-scan
```

Criterion writes its normal comparison data and reports under
`target/criterion/`. Do not commit those machine-specific results.

## Retrieval on an existing corpus

`retrieve_corpus` times `KindlingService::retrieve_at` against a database you
already have, and prints each query's timings and ordered result ids as JSON,
so two builds can be compared for speed and identical results:

```bash
cargo build --release -p kindling-bench --bin retrieve_corpus
target/release/retrieve_corpus <db> <now_ms> <scope|-> <max_candidates> <reps> <query>...
```

`scope` is `session=<id>`, `repo=<id>`, a bare repo id, or `-` for none.

It opens the database writable, which runs any pending migration, so point it
at a copy. When comparing two builds, give each its own `CARGO_TARGET_DIR`.

**Retrieval latency budget.** A change on the retrieval path passes when each
query's p50 stays within 10% of the baseline build's p50 or within +0.2 ms of
it, whichever is looser, on the same corpus and machine (SUMM-001, #365). Fast
queries are judged by the absolute bound, where 10% of a sub-millisecond p50 is
noise.

## Workload and resource profile

The profiler emits stable-schema JSON suitable for archiving or comparing in
CI and lab runs:

```bash
cargo run -p kindling-bench --release -- --profile smoke --pretty
cargo run -p kindling-bench --release -- --profile standard > kindling-perf.json
cargo run -p kindling-bench --release -- --profile stress > kindling-stress.json

# Per-group resource isolation (recommended for release RSS/thread/FD gates):
cargo run -p kindling-bench --release -- --profile standard --isolated-process \
  > kindling-perf-isolated.json
```

Do **not** commit `kindling-perf.json` / `kindling-stress.json` or Criterion
trees here. Consumer-side historical tables live in the **anvil** repo under
`benchmarks/history/kindling/`.

| Profile    | Purpose                          | Seed rows | Measured writes | Concurrent writes | Spool/replay rows |
| ---------- | -------------------------------- | --------: | --------------: | ----------------: | ----------------: |
| `smoke`    | Fast correctness and local check |     2,000 |             200 |               200 |               100 |
| `standard` | Representative workstation run   |    20,000 |           2,000 |             4,000 |             1,000 |
| `stress`   | Scaling and resource pressure    |   200,000 |          20,000 |            32,000 |           100,000 |

Latency is reported in microseconds with min, mean, p50, p95, p99, max, and
operations/second. Full-scan metrics also report rows processed so pagination
completeness is visible. Outage writes include aggregate, first-10%, and
last-10% windows so backlog-dependent latency is not hidden by one percentile.

The `daemon` group's `spooled-append-warm` writes go through the runtime's
spooled client but time only the writes that reached the daemon. A write the
client buffered to the spool is left out of the samples and counted in the
metric's `spooled` field (warmup writes included, since the next delivered
write replays them), which the report omits when it is zero. This metric is
not part of the release gate.

Resource sampling uses `/proc/self` on Linux. Default mode is **in-process**:
groups share one process, so RSS/thread peaks can accumulate across groups
(directional only). Prefer **`--isolated-process`** when collecting numbers for
release resource gates: each group runs in a fresh child so deltas are
per-workload. Each group's `resources.processId` names the process that took
its samples, so a report shows whether groups shared one. `--only-group NAME`
runs one group; with `--isolated-process` (or `--measurement-scope
isolated-child`) that group also runs in a fresh child process.

Each group reports:

- average CPU in saturated-core units (`1.0` = one fully used core), normalised
  by the online CPUs in `/proc/stat`, so it stays correct under an affinity
  mask or CPU quota;
- start/end/peak RSS and peak-over-start;
- threads and file descriptors with peak-over-start deltas;
- **physical** `read_bytes` / `write_bytes` (kernel disk accounting — often `0`
  on tmpfs or when writeback has not flushed);
- **logical** `logicalReadBytes` / `logicalWriteBytes` (`rchar` / `wchar`) which
  still advance when physical counters stay flat. The sampler's own `/proc`
  reads are counted and subtracted exactly, so an idle window reports `0`.

If the background resource sampler fails, the benchmark returns an error instead
of emitting a successful report with fabricated default resource measurements.
Successful reports retain the schema described above.

Unsupported operating systems return `available: false` and `null` resource
fields while still producing latency, throughput, and storage measurements.

For comparable numbers, use the same release build, hardware, filesystem,
power profile, dataset profile, and background-load conditions. Run the suite
more than once and use Criterion's comparison rather than treating a single
profiler run as a regression threshold.

## Keyed durable writes and the release gate

The `keyed-durable` group measures keyed generic-event appends, each of which
fsyncs its commit, beside ordinary appends on the same project:

| Metric                                | Shape                                                                                     |
| ------------------------------------- | ----------------------------------------------------------------------------------------- |
| `ordinary-append-mixed`               | Closed-loop ordinary appends for the window, with keyed appends at 5/s alongside          |
| `keyed-append-mixed`                  | The keyed appends made during the mixed window                                            |
| `keyed-append-replay`                 | Byte-identical replays of committed keys (no fsync)                                       |
| `keyed-append-durable-{1,5,20,50}ps`  | Unique keys, paced closed loop                                                            |
| `keyed-append-durable-saturated`      | Unique keys, back to back                                                                 |
| `keyed-append-durable-open-loop-50ps` | Unique keys sent at fixed times whatever is in flight, timed from the scheduled send time |

The group's `durability` record names the data directory's filesystem, the
`synchronous` mode on each path, `fullfsync` and `checkpointFullfsync` (macOS),
and `durabilityMeasured`, which is false for tmpfs, ramfs and any filesystem
it does not recognise. The window, replay count and saturated count come from
the profile (`keyedWindowMs`, `keyedReplays`, `keyedSaturatedOperations`).

Durable numbers depend on the disk, so point `--data-dir` at a real local
disk. Most Linux systems mount `/tmp` as tmpfs. Release prep runs the gate on
ext4:

```bash
cargo run -p kindling-bench --release -- --profile standard \
  --only-group keyed-durable --runs 5 --data-dir /path/on/ext4 --pretty \
  > kindling-keyed-gate.json
```

With `--runs N` the output holds every run and a `gate`. Add
`--isolated-process` to run each repetition in its own fresh child process;
by default the repetitions share the harness process. The gate takes the
median across runs of each run's p95 for `ordinary-append-mixed` and
`keyed-append-replay`, and each must be below 1 ms:

| Outcome          | When                                                  | Exit |
| ---------------- | ----------------------------------------------------- | ---: |
| `pass`           | ext4, durability measured, both medians under budget  |    0 |
| `fail`           | ext4, durability measured, a median at or over budget |    2 |
| `not-applicable` | Another disk filesystem, such as APFS: reported only  |    0 |
| `not-measured`   | tmpfs, ramfs or an unrecognised filesystem            |    2 |

`ordinary-append-mixed` writes through the runtime's spooled client but times
only the writes that reached the daemon. A write the client buffered to the
spool is left out of the samples and counted in the metric's `spooled` field
(warmup writes included, since the next delivered write replays them). The
gate refuses a run with any spooled gated write as incomplete: the command
exits non-zero with an error and no verdict, like a run with no samples.
It refuses the runs the same way when they were made on different
filesystems, or when any run's `durabilityMeasured` disagrees with its
filesystem (for example tmpfs recorded as measured, or ext4 as unmeasured),
since every run must be classified the same way before a verdict is given.

A `fail` blocks the release and returns the decision to the maintainer. The
same command on macOS gives the APFS report; there, keyed writes at 5/s can
push ordinary p95 past the budget, because `F_FULLFSYNC` takes about 10–30 ms.
Record both runs in `ENGINEERING-HISTORY.md`, not in this crate.

The exact-SHA hosted macOS workflow in
[APFS benchmark report](../../docs/guides/apfs-benchmark.md) produces the
APFS report on a clean ephemeral runner. It verifies a fresh real APFS data
directory, keeps all five runs, and applies no APFS numeric gate.
