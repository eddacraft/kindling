//! End-to-end workload profiles over the in-process service and bundled daemon.

use std::error::Error;
use std::future::Future;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kindling_client::spool::{AppendOutcome, SpoolError, SpooledClient};
use kindling_client::{
    Client, ClientConfig, GenericEvent, GenericEventOptions, Spawner, Transport,
    EXPECTED_SCHEMA_VERSION,
};
use kindling_runtime::{Runtime, RuntimeConfig, SpawnStrategy};
use kindling_service::{AppendObservationOptions, KindlingService};
use kindling_types::{
    ListObservationsRequest, ObservationInput, ObservationKind, RetrieveOptions, ScopeIds,
};
use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use crate::filesystem::DurabilityInfo;
use crate::profile::Profile;
use crate::resources::{ResourceSampler, ResourceSummary};
use crate::statistics::LatencySummary;

type BoxError = Box<dyn Error + Send + Sync>;

const PROJECT_ROOT: &str = "benchmark-project";
const SESSION_ID: &str = "benchmark-session";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BenchmarkReport {
    pub schema_version: u32,
    pub generated_at_epoch_ms: u128,
    pub profile: Profile,
    pub system: SystemInfo,
    pub groups: Vec<WorkloadGroup>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemInfo {
    pub os: String,
    pub architecture: String,
    pub logical_cpus: usize,
    pub release_build: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkloadGroup {
    pub name: String,
    pub description: String,
    pub metrics: Vec<WorkloadMetric>,
    pub resources: ResourceSummary,
    pub storage_bytes: u64,
    pub spool_bytes: u64,
    /// How the group's writes were made durable. Recorded only by groups that
    /// measure durable writes (`keyed-durable`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durability: Option<DurabilityInfo>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkloadMetric {
    pub name: String,
    pub operation_count: usize,
    pub rows_processed: Option<usize>,
    pub latency: LatencySummary,
    /// Writes the [`SpooledClient`](kindling_client::SpooledClient) answered
    /// by buffering to the spool instead of reaching the daemon. They are
    /// left out of `operation_count` and `latency`, and a gated metric with
    /// any makes its run incomplete (the gate refuses it). Recorded only by
    /// workloads that write through the spooled client to measure daemon
    /// appends; omitted from the report when zero.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub spooled: usize,
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

/// Ordinary appends made through the spooled client to measure the daemon.
/// Only a delivered write is a sample; a spooled one is counted, because its
/// latency is a local file append, and the next delivered call replays it.
#[derive(Debug, Default)]
struct DeliveredAppends {
    samples: Vec<Duration>,
    spooled: usize,
}

impl DeliveredAppends {
    /// Record a measured write that took `elapsed`.
    fn record(&mut self, outcome: &AppendOutcome, elapsed: Duration) {
        match outcome {
            AppendOutcome::Delivered(_) => self.samples.push(elapsed),
            AppendOutcome::Spooled => self.spooled += 1,
        }
    }

    /// Count an unmeasured (warmup) write if it was spooled: its replay lands
    /// inside a measured call.
    fn record_unmeasured(&mut self, outcome: &AppendOutcome) {
        if matches!(outcome, AppendOutcome::Spooled) {
            self.spooled += 1;
        }
    }

    /// Make an unmeasured warmup write through `spooled` for each of
    /// `indices`.
    async fn warm_up(
        &mut self,
        spooled: &SpooledClient,
        indices: Range<usize>,
    ) -> Result<(), SpoolError> {
        for index in indices {
            let outcome = spooled.append_observation(input(index), None, None).await?;
            self.record_unmeasured(&outcome);
        }
        Ok(())
    }

    /// Make a timed write through `spooled` for each of `indices`, and return
    /// how long they took in all.
    async fn measure(
        &mut self,
        spooled: &SpooledClient,
        indices: Range<usize>,
    ) -> Result<Duration, SpoolError> {
        let start = Instant::now();
        for index in indices {
            let started = Instant::now();
            let outcome = spooled.append_observation(input(index), None, None).await?;
            self.record(&outcome, started.elapsed());
        }
        Ok(start.elapsed())
    }

    fn into_metric(self, name: &str, elapsed: Duration) -> WorkloadMetric {
        WorkloadMetric {
            spooled: self.spooled,
            ..metric(name, self.samples, elapsed, None)
        }
    }
}

/// How resource measurements are attributed across groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MeasurementMode {
    /// All groups share one process (historical default; RSS is cumulative).
    #[default]
    InProcess,
    /// Each group runs in a fresh child process so RSS/threads/FDs are per-group.
    IsolatedChild,
}

/// How a run is measured and where its temporary data lives.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunOptions {
    pub mode: MeasurementMode,
    /// Directory under which each group creates its temporary home; the
    /// system temp directory when `None`. Durable-write numbers depend on its
    /// filesystem, so the release gate points it at a real disk.
    pub data_dir: Option<PathBuf>,
}

impl RunOptions {
    #[must_use]
    pub fn with_mode(mode: MeasurementMode) -> Self {
        Self {
            mode,
            data_dir: None,
        }
    }
}

/// The group the ext4 release gate runs.
pub const KEYED_DURABLE_GROUP: &str = "keyed-durable";

/// Hidden flag that marks an invocation as the child `run_group_isolated`
/// spawned. Only that child measures an isolated group in its own process;
/// any other `--only-group` run in isolated mode spawns one (GH-608).
pub const HARNESS_CHILD_FLAG: &str = "--harness-child";

const GROUP_NAMES: &[&str] = &[
    "cold-start",
    "direct-service",
    "daemon",
    "outage-recovery",
    KEYED_DURABLE_GROUP,
];

/// Keyed rates of the paced closed-loop sweep, per second.
const KEYED_SWEEP_RATES: [u32; 4] = [1, 5, 20, 50];
/// Keyed rate alongside the mixed ordinary workload, per second.
const KEYED_MIXED_RATE: u32 = 5;
/// Rate of the open-loop keyed variant, per second.
const KEYED_OPEN_LOOP_RATE: u32 = 50;
/// Keyed writes made before measuring, so the first measured commit does not
/// pay the barrier checkpoint that follows an open.
const KEYED_WARMUP: usize = 5;

pub async fn run(profile: Profile) -> Result<BenchmarkReport, BoxError> {
    run_with_mode(profile, MeasurementMode::InProcess).await
}

pub async fn run_with_mode(
    profile: Profile,
    mode: MeasurementMode,
) -> Result<BenchmarkReport, BoxError> {
    run_with_options(profile, &RunOptions::with_mode(mode)).await
}

pub async fn run_with_options(
    profile: Profile,
    opts: &RunOptions,
) -> Result<BenchmarkReport, BoxError> {
    let groups = match opts.mode {
        MeasurementMode::InProcess => {
            vec![
                cold_start_group(&profile, opts).await?,
                direct_service_group(&profile, opts)?,
                daemon_group(&profile, opts).await?,
                spool_group(&profile, opts).await?,
                keyed_durable_group(&profile, opts).await?,
            ]
        }
        MeasurementMode::IsolatedChild => run_groups_isolated(&profile, opts)?,
    };
    Ok(BenchmarkReport {
        schema_version: 1,
        generated_at_epoch_ms: SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
        profile,
        system: SystemInfo {
            os: std::env::consts::OS.to_string(),
            architecture: std::env::consts::ARCH.to_string(),
            logical_cpus: std::thread::available_parallelism()
                .map_or(1, std::num::NonZeroUsize::get),
            release_build: !cfg!(debug_assertions),
        },
        groups,
    })
}

/// Run a single named group in the current process (child entrypoint).
pub async fn run_group(
    profile: Profile,
    group: &str,
    mode: MeasurementMode,
) -> Result<WorkloadGroup, BoxError> {
    run_group_with(profile, group, &RunOptions::with_mode(mode)).await
}

/// Run a single named group with explicit options.
pub async fn run_group_with(
    profile: Profile,
    group: &str,
    opts: &RunOptions,
) -> Result<WorkloadGroup, BoxError> {
    match group {
        "cold-start" => cold_start_group(&profile, opts).await,
        "direct-service" => direct_service_group(&profile, opts),
        "daemon" => daemon_group(&profile, opts).await,
        "outage-recovery" => spool_group(&profile, opts).await,
        KEYED_DURABLE_GROUP => keyed_durable_group(&profile, opts).await,
        other => Err(format!(
            "unknown group '{other}'; expected one of {}",
            GROUP_NAMES.join(", ")
        )
        .into()),
    }
}

fn run_groups_isolated(
    profile: &Profile,
    opts: &RunOptions,
) -> Result<Vec<WorkloadGroup>, BoxError> {
    GROUP_NAMES
        .iter()
        .map(|group| run_group_isolated(profile, group, opts))
        .collect()
}

/// Run one named group in a fresh child process of this binary and return
/// the group it reports. Every call is its own process, so repeated calls
/// (`--runs N` with isolated measurement) never share one (GH-506).
///
/// The child is `std::env::current_exe()`, so only the `kindling-bench`
/// binary itself can call this: from any other executable it would re-run
/// that executable with the benchmark's arguments.
pub fn run_group_isolated(
    profile: &Profile,
    group: &str,
    opts: &RunOptions,
) -> Result<WorkloadGroup, BoxError> {
    let exe = std::env::current_exe()?;
    // Pass the full profile (not just its name) so a customized profile is
    // honoured by each child instead of being reconstructed as a preset.
    let profile_json = serde_json::to_string(profile)?;
    let mut command = Command::new(&exe);
    command.args([
        "--profile-json",
        &profile_json,
        "--only-group",
        group,
        "--measurement-scope",
        "isolated-child",
        HARNESS_CHILD_FLAG,
    ]);
    if let Some(data_dir) = &opts.data_dir {
        command.arg("--data-dir").arg(data_dir);
    }
    let output = command.output()?;
    if !output.status.success() {
        return Err(format!(
            "isolated group '{group}' failed (status {}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    serde_json::from_slice(&output.stdout).map_err(|err| {
        format!(
            "failed to parse isolated group '{group}' stdout: {err}; body={}",
            String::from_utf8_lossy(&output.stdout)
        )
        .into()
    })
}

/// A fresh temporary home under the run's data directory.
fn temp_home(opts: &RunOptions) -> io::Result<TempDir> {
    match &opts.data_dir {
        Some(dir) => tempfile::tempdir_in(dir),
        None => tempfile::tempdir(),
    }
}

fn resource_sampler(mode: MeasurementMode) -> ResourceSampler {
    match mode {
        MeasurementMode::InProcess => ResourceSampler::start(Duration::from_millis(2)),
        MeasurementMode::IsolatedChild => {
            ResourceSampler::start_isolated_child(Duration::from_millis(2))
        }
    }
}

async fn cold_start_group(profile: &Profile, opts: &RunOptions) -> Result<WorkloadGroup, BoxError> {
    let sampler = resource_sampler(opts.mode);
    let mut samples = Vec::with_capacity(profile.cold_starts);
    let elapsed = Instant::now();
    let mut storage_bytes = 0u64;
    for _ in 0..profile.cold_starts {
        let temp = temp_home(opts)?;
        let started = Instant::now();
        let runtime = Runtime::start(RuntimeConfig::with_home(
            temp.path(),
            PROJECT_ROOT,
            SpawnStrategy::Embedded,
        ))
        .await?;
        samples.push(started.elapsed());
        runtime.shutdown().await?;
        storage_bytes = storage_bytes.saturating_add(directory_size(temp.path())?);
    }
    let elapsed = elapsed.elapsed();
    Ok(WorkloadGroup {
        name: "cold-start".into(),
        description: "Fresh bundled daemon startup through a health-ready runtime".into(),
        metrics: vec![metric("runtime-start", samples, elapsed, None)],
        resources: sampler.finish()?,
        storage_bytes,
        spool_bytes: 0,
        durability: None,
    })
}

fn direct_service_group(profile: &Profile, opts: &RunOptions) -> Result<WorkloadGroup, BoxError> {
    let temp = temp_home(opts)?;
    let service = KindlingService::open(&temp.path().join("kindling.db"))?;
    for index in 0..profile.warmup_operations {
        service.append_observation(input(index), AppendObservationOptions::default())?;
    }

    let sampler = resource_sampler(opts.mode);
    let write_start = Instant::now();
    let mut write_samples = Vec::with_capacity(profile.write_operations);
    for index in 0..profile.write_operations {
        let started = Instant::now();
        service.append_observation(
            input(profile.warmup_operations + index),
            AppendObservationOptions::default(),
        )?;
        write_samples.push(started.elapsed());
    }
    let write_elapsed = write_start.elapsed();

    seed_service(&service, profile.seed_observations)?;
    let (page_samples, page_elapsed, page_rows) = measure_sync(profile.read_repetitions, || {
        let page = service.list_observations(list_request(profile.page_limit, None))?;
        Ok(page.observations.len())
    })?;
    let (scan_samples, scan_elapsed, scan_rows) = measure_sync(profile.read_repetitions, || {
        list_all_service(&service, profile.page_limit)
    })?;
    let (retrieve_samples, retrieve_elapsed, retrieve_rows) =
        measure_sync(profile.read_repetitions, || {
            let result = service.retrieve(retrieve_options())?;
            Ok(result.candidates.len())
        })?;

    Ok(WorkloadGroup {
        name: "direct-service".into(),
        description: "SQLite/service baseline without daemon transport".into(),
        metrics: vec![
            metric("append", write_samples, write_elapsed, None),
            metric("list-page", page_samples, page_elapsed, Some(page_rows)),
            metric(
                "list-full-scan",
                scan_samples,
                scan_elapsed,
                Some(scan_rows),
            ),
            metric(
                "ranked-retrieve",
                retrieve_samples,
                retrieve_elapsed,
                Some(retrieve_rows),
            ),
        ],
        resources: sampler.finish()?,
        storage_bytes: directory_size(temp.path())?,
        spool_bytes: 0,
        durability: None,
    })
}

async fn daemon_group(profile: &Profile, opts: &RunOptions) -> Result<WorkloadGroup, BoxError> {
    let temp = temp_home(opts)?;
    let runtime = Runtime::start(RuntimeConfig::with_home(
        temp.path(),
        PROJECT_ROOT,
        SpawnStrategy::Embedded,
    ))
    .await?;
    // Only delivered writes are samples: a spooled one never reached the
    // daemon, so it is counted instead (warmup writes too, since the next
    // delivered write replays them).
    let mut writes = DeliveredAppends::default();
    writes
        .warm_up(runtime.spooled_client(), 0..profile.warmup_operations)
        .await?;

    let sampler = resource_sampler(opts.mode);
    let write_elapsed = writes
        .measure(
            runtime.spooled_client(),
            profile.warmup_operations..profile.warmup_operations + profile.write_operations,
        )
        .await?;

    let concurrent_start = Instant::now();
    let concurrent_samples = concurrent_appends(
        runtime.client().clone(),
        profile.concurrent_writers,
        profile.writes_per_task,
    )
    .await?;
    let concurrent_elapsed = concurrent_start.elapsed();

    seed_client(runtime.client(), profile.seed_observations).await?;
    let (page_samples, page_elapsed, page_rows) = measure_async(profile.read_repetitions, || {
        let client = runtime.client().clone();
        async move {
            let page = client
                .list_observations(list_request(profile.page_limit, None))
                .await?;
            Ok::<usize, kindling_client::ClientError>(page.observations.len())
        }
    })
    .await?;
    let (scan_samples, scan_elapsed, scan_rows) = measure_async(profile.read_repetitions, || {
        let client = runtime.client().clone();
        async move { list_all_client(&client, profile.page_limit).await }
    })
    .await?;
    let (retrieve_samples, retrieve_elapsed, retrieve_rows) =
        measure_async(profile.read_repetitions, || {
            let client = runtime.client().clone();
            async move {
                let result = client.retrieve(retrieve_options()).await?;
                Ok::<usize, kindling_client::ClientError>(result.candidates.len())
            }
        })
        .await?;

    let resources = sampler.finish()?;
    let storage_bytes = directory_size(temp.path())?;
    runtime.shutdown().await?;
    Ok(WorkloadGroup {
        name: "daemon".into(),
        description: "Bundled daemon round trips, exhaustive reads, and concurrent writers".into(),
        metrics: vec![
            writes.into_metric("spooled-append-warm", write_elapsed),
            metric(
                "append-concurrent",
                concurrent_samples,
                concurrent_elapsed,
                None,
            ),
            metric("list-page", page_samples, page_elapsed, Some(page_rows)),
            metric(
                "list-full-scan",
                scan_samples,
                scan_elapsed,
                Some(scan_rows),
            ),
            metric(
                "ranked-retrieve",
                retrieve_samples,
                retrieve_elapsed,
                Some(retrieve_rows),
            ),
        ],
        resources,
        storage_bytes,
        spool_bytes: file_size(&temp.path().join("spool.ndjson")),
        durability: None,
    })
}

/// A client whose daemon under `home` is missing and cannot be spawned, so
/// every write through a [`SpooledClient`] over it is spooled.
fn unavailable_client(home: &Path) -> Client {
    Client::with_config(ClientConfig {
        socket_path: home.join("missing.sock"),
        port_path: home.join("missing.port"),
        project_root: PROJECT_ROOT.into(),
        expected_schema_version: EXPECTED_SCHEMA_VERSION,
        connect_timeout: Duration::from_millis(5),
        poll_interval: Duration::from_millis(1),
        spawn: Spawner::custom(|| {
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                "benchmark daemon intentionally unavailable",
            ))
        }),
        transport: Transport::default(),
        spawn_log_path: None,
    })
}

async fn spool_group(profile: &Profile, opts: &RunOptions) -> Result<WorkloadGroup, BoxError> {
    let temp = temp_home(opts)?;
    let spool_path = temp.path().join("spool.ndjson");
    let spooled = SpooledClient::new(unavailable_client(temp.path()), spool_path.clone());
    let sampler = resource_sampler(opts.mode);
    let spool_start = Instant::now();
    let mut spool_samples = Vec::with_capacity(profile.spool_operations);
    for index in 0..profile.spool_operations {
        let started = Instant::now();
        spooled.append_observation(input(index), None, None).await?;
        spool_samples.push(started.elapsed());
    }
    let spool_elapsed = spool_start.elapsed();
    let (early, late) = outage_windows(&spool_samples);
    let (early_samples, late_samples) = (early.to_vec(), late.to_vec());
    let early_elapsed: Duration = early_samples.iter().copied().sum();
    let late_elapsed: Duration = late_samples.iter().copied().sum();
    let spool_bytes = file_size(&spool_path);
    drop(spooled);

    let mut runtime_config =
        RuntimeConfig::with_home(temp.path(), PROJECT_ROOT, SpawnStrategy::Embedded);
    runtime_config.spool_path = Some(spool_path.clone());
    let runtime = Runtime::start(runtime_config).await?;
    let flush_start = Instant::now();
    let flush_report = runtime.spooled_client().flush().await?;
    let flush_elapsed = flush_start.elapsed();
    let flush_samples = [flush_elapsed];
    let resources = sampler.finish()?;
    let storage_bytes = directory_size(temp.path())?;
    runtime.shutdown().await?;

    Ok(WorkloadGroup {
        name: "outage-recovery".into(),
        description: "Unavailable-daemon buffering followed by durable replay".into(),
        metrics: vec![
            metric("spool-append", spool_samples, spool_elapsed, None),
            metric("spool-append-early", early_samples, early_elapsed, None),
            metric("spool-append-late", late_samples, late_elapsed, None),
            WorkloadMetric {
                name: "spool-replay".into(),
                operation_count: flush_report.replayed,
                rows_processed: Some(flush_report.replayed),
                latency: LatencySummary::from_samples_with_operations(
                    &flush_samples,
                    flush_elapsed,
                    flush_report.replayed,
                ),
                spooled: 0,
            },
        ],
        resources,
        storage_bytes,
        spool_bytes,
        durability: None,
    })
}

/// The first and last tenth of the spool appends, at least one sample each,
/// so the report shows whether appends slow as the spool grows. With no
/// samples (a profile of zero spool operations) both windows are empty, and
/// their metrics report zero operations like any other empty workload.
fn outage_windows(samples: &[Duration]) -> (&[Duration], &[Duration]) {
    let window = (samples.len() / 10).max(1).min(samples.len());
    (&samples[..window], &samples[samples.len() - window..])
}

/// Keyed durable appends (each commit fsyncs) beside ordinary appends, on one
/// project through the bundled daemon: the spec's `keyed-durable` group and
/// the workloads behind the ext4 release gate.
async fn keyed_durable_group(
    profile: &Profile,
    opts: &RunOptions,
) -> Result<WorkloadGroup, BoxError> {
    let temp = temp_home(opts)?;
    let durability = DurabilityInfo::for_dir(temp.path());
    let runtime = Runtime::start(RuntimeConfig::with_home(
        temp.path(),
        PROJECT_ROOT,
        SpawnStrategy::Embedded,
    ))
    .await?;
    let client = runtime.client().clone();
    let mut keys = KeySequence::default();
    let mut ordinary = DeliveredAppends::default();
    for index in 0..profile.warmup_operations {
        let outcome = runtime
            .spooled_client()
            .append_observation(input(index), None, None)
            .await?;
        ordinary.record_unmeasured(&outcome);
    }
    for _ in 0..KEYED_WARMUP {
        keyed_append(&client, &keys.next_event()).await?;
    }

    let sampler = resource_sampler(opts.mode);
    let window = Duration::from_millis(profile.keyed_window_ms);
    let mut metrics = Vec::new();

    // Closed-loop ordinary writes for the window, with keyed writes at 5/s
    // on the same project in the background. `beside` stops the keyed writer
    // if an ordinary append fails or this group is cancelled.
    let keyed_background = paced(
        client.clone(),
        KEYED_MIXED_RATE,
        keys.events(paced_count(KEYED_MIXED_RATE, profile.keyed_window_ms)),
    );
    // Only delivered writes are samples: a spooled one never reached the
    // daemon, so it is counted and the gate refuses the run.
    let ordinary_window = async {
        let ordinary_start = Instant::now();
        let mut index = profile.warmup_operations;
        while ordinary_start.elapsed() < window {
            let started = Instant::now();
            let outcome = runtime
                .spooled_client()
                .append_observation(input(index), None, None)
                .await?;
            ordinary.record(&outcome, started.elapsed());
            index += 1;
        }
        Ok(ordinary_start.elapsed())
    };
    let (ordinary_elapsed, mixed) = beside(keyed_background, ordinary_window).await?;
    let (mixed_samples, mixed_elapsed) = mixed?;
    metrics.push(ordinary.into_metric("ordinary-append-mixed", ordinary_elapsed));
    metrics.push(metric(
        "keyed-append-mixed",
        mixed_samples,
        mixed_elapsed,
        None,
    ));

    // Byte-identical replays of committed keys: answered from the row, so a
    // replay never fsyncs.
    let committed = keys.events(profile.keyed_replays);
    let mut receipts = Vec::with_capacity(committed.len());
    for event in &committed {
        receipts.push(keyed_append(&client, event).await?);
    }
    let replay_start = Instant::now();
    let mut replay_samples = Vec::with_capacity(committed.len());
    for (event, first) in committed.iter().zip(&receipts) {
        let started = Instant::now();
        let replay = keyed_append(&client, event).await?;
        replay_samples.push(started.elapsed());
        if replay.event_id != first.event_id {
            return Err(format!("replay of key {} returned a new event", event.key).into());
        }
    }
    metrics.push(metric(
        "keyed-append-replay",
        replay_samples,
        replay_start.elapsed(),
        None,
    ));

    // Unique keys at each paced rate, closed loop.
    for rate in KEYED_SWEEP_RATES {
        let events = keys.events(paced_count(rate, profile.keyed_window_ms));
        let (samples, elapsed) = paced(client.clone(), rate, events).await?;
        metrics.push(metric(
            &format!("keyed-append-durable-{rate}ps"),
            samples,
            elapsed,
            None,
        ));
    }

    // Unique keys back to back.
    let saturated = keys.events(profile.keyed_saturated_operations);
    let saturated_start = Instant::now();
    let mut saturated_samples = Vec::with_capacity(saturated.len());
    for event in &saturated {
        let started = Instant::now();
        keyed_append(&client, event).await?;
        saturated_samples.push(started.elapsed());
    }
    metrics.push(metric(
        "keyed-append-durable-saturated",
        saturated_samples,
        saturated_start.elapsed(),
        None,
    ));

    // Open loop: each send starts at its scheduled time whatever is still in
    // flight, and its latency counts from that time, so a slow commit shows
    // up in the writes queued behind it.
    let events = keys.events(paced_count(KEYED_OPEN_LOOP_RATE, profile.keyed_window_ms));
    let (samples, elapsed) = open_loop(client.clone(), KEYED_OPEN_LOOP_RATE, events).await?;
    metrics.push(metric(
        &format!("keyed-append-durable-open-loop-{KEYED_OPEN_LOOP_RATE}ps"),
        samples,
        elapsed,
        None,
    ));

    let resources = sampler.finish()?;
    let storage_bytes = directory_size(temp.path())?;
    let spool_bytes = file_size(&temp.path().join("spool.ndjson"));
    runtime.shutdown().await?;
    Ok(WorkloadGroup {
        name: KEYED_DURABLE_GROUP.into(),
        description: "Keyed durable appends (an fsync per commit) beside ordinary appends on one \
                      project: the ext4 release gate"
            .into(),
        metrics,
        resources,
        storage_bytes,
        spool_bytes,
        durability: Some(durability),
    })
}

/// Run `foreground` while `background` runs as its own task, and return both
/// results.
///
/// The background task never outlives the call. Dropping a tokio
/// `JoinHandle` detaches its task, so a bare `?` after the spawn would leave
/// it writing to a daemon that is being shut down. When `foreground` fails,
/// the task is aborted and joined before the error returns; its own result is
/// discarded, since the foreground error is the cause. When the returned
/// future is dropped (cancelled), [`AbortOnDrop`] aborts the task: a drop
/// cannot wait, so it stops at its next await point.
async fn beside<B, F, T>(background: B, foreground: F) -> Result<(T, B::Output), BoxError>
where
    B: Future + Send + 'static,
    B::Output: Send + 'static,
    F: Future<Output = Result<T, BoxError>>,
{
    let mut task = AbortOnDrop(tokio::spawn(background));
    match foreground.await {
        Ok(value) => Ok((value, (&mut task.0).await?)),
        Err(error) => {
            task.0.abort();
            // Cancelled, or finished first: either way the task is gone.
            let _ = (&mut task.0).await;
            Err(error)
        }
    }
}

/// Aborts its task when dropped, so the task cannot outlive its owner.
/// Aborting a task that has already finished does nothing.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Writes a step at `rate`/s sends over `window_ms`, never fewer than one.
fn paced_count(rate: u32, window_ms: u64) -> usize {
    usize::try_from(u64::from(rate) * window_ms / 1000)
        .unwrap_or(usize::MAX)
        .max(1)
}

/// Send `events` at `rate`/s, closed loop: each send waits for its tick and
/// for the previous send, so a slow commit delays the ones after it.
async fn paced(
    client: Client,
    rate: u32,
    events: Vec<GenericEvent>,
) -> Result<(Vec<Duration>, Duration), BoxError> {
    let period = Duration::from_secs(1) / rate;
    let start = tokio::time::Instant::now();
    let mut samples = Vec::with_capacity(events.len());
    for (tick, event) in (0u32..).zip(&events) {
        tokio::time::sleep_until(start + period * tick).await;
        let started = Instant::now();
        keyed_append(&client, event).await?;
        samples.push(started.elapsed());
    }
    Ok((samples, start.elapsed()))
}

/// Send `events` at `rate`/s, open loop, measuring each from its scheduled
/// send time.
async fn open_loop<A: Appender>(
    client: A,
    rate: u32,
    events: Vec<GenericEvent>,
) -> Result<(Vec<Duration>, Duration), BoxError> {
    let period = Duration::from_secs(1) / rate;
    let start = tokio::time::Instant::now();
    let sends = (0u32..).zip(events).map(|(tick, event)| {
        let client = client.clone();
        let scheduled = start + period * tick;
        async move {
            tokio::time::sleep_until(scheduled).await;
            client.append_keyed(&event).await?;
            Ok(scheduled.elapsed())
        }
    });
    let samples = join_all(sends).await?;
    Ok((samples, start.elapsed()))
}

/// Spawn each of `tasks` as its own tokio task and return their outputs in
/// the order given.
///
/// No task outlives the call. At the first task to fail, in the order they
/// finish, every other task is aborted and joined before that error returns.
/// When the returned future is dropped (cancelled), the [`JoinSet`] aborts
/// every task still running: a drop cannot wait, so each stops at its next
/// await point.
///
/// [`JoinSet`]: tokio::task::JoinSet
async fn join_all<T, F>(tasks: impl IntoIterator<Item = F>) -> Result<Vec<T>, BoxError>
where
    T: Send + 'static,
    F: Future<Output = Result<T, BoxError>> + Send + 'static,
{
    let mut set = tokio::task::JoinSet::new();
    let mut outputs = Vec::new();
    for (index, task) in tasks.into_iter().enumerate() {
        set.spawn(async move { (index, task.await) });
        outputs.push(None);
    }
    while let Some(joined) = set.join_next().await {
        let failure: BoxError = match joined {
            Ok((index, Ok(output))) => {
                outputs[index] = Some(output);
                continue;
            }
            Ok((_, Err(error))) => error,
            Err(join_error) => join_error.into(),
        };
        set.shutdown().await;
        return Err(failure);
    }
    Ok(outputs.into_iter().flatten().collect())
}

/// The writes `open_loop` and `concurrent_appends` send: [`Client`] in the
/// benchmark, and a fake in tests, so their failure paths run without a
/// daemon.
trait Appender: Clone + Send + Sync + 'static {
    /// Append the ordinary observation `input(index)`.
    fn append_ordinary(&self, index: usize) -> impl Future<Output = Result<(), BoxError>> + Send;

    /// Append one keyed generic event.
    fn append_keyed(
        &self,
        event: &GenericEvent,
    ) -> impl Future<Output = Result<(), BoxError>> + Send;
}

impl Appender for Client {
    async fn append_ordinary(&self, index: usize) -> Result<(), BoxError> {
        self.append_observation(input(index), None, None).await?;
        Ok(())
    }

    async fn append_keyed(&self, event: &GenericEvent) -> Result<(), BoxError> {
        keyed_append(self, event).await?;
        Ok(())
    }
}

async fn keyed_append(
    client: &Client,
    event: &GenericEvent,
) -> Result<kindling_client::GenericEventReceipt, BoxError> {
    Ok(client
        .append_generic_event(event, &GenericEventOptions::default())
        .await?)
}

/// Unique keys for one group run.
#[derive(Default)]
struct KeySequence {
    next: usize,
}

impl KeySequence {
    fn next_event(&mut self) -> GenericEvent {
        let key = format!("bench-key-{:08}", self.next);
        self.next += 1;
        GenericEvent {
            envelope_version: 1,
            schema_name: "bench.keyed-durable".into(),
            schema_version: 1,
            payload: format!(
                "{{\"bench\":\"keyed-durable\",\"key\":\"{key}\",\"pad\":\"{}\"}}",
                "x".repeat(192)
            )
            .into_bytes(),
            key,
            scope_ids: ScopeIds::default(),
        }
    }

    fn events(&mut self, count: usize) -> Vec<GenericEvent> {
        (0..count).map(|_| self.next_event()).collect()
    }
}

fn metric(
    name: &str,
    samples: Vec<Duration>,
    elapsed: Duration,
    rows_processed: Option<usize>,
) -> WorkloadMetric {
    WorkloadMetric {
        name: name.into(),
        operation_count: samples.len(),
        rows_processed,
        latency: LatencySummary::from_samples(&samples, elapsed),
        spooled: 0,
    }
}

fn input(index: usize) -> ObservationInput {
    ObservationInput {
        id: None,
        kind: ObservationKind::Command,
        content: format!(
            "command invocation {index}: validate authentication cache and feature flags"
        ),
        provenance: None,
        ts: None,
        scope_ids: benchmark_scope(),
        redacted: None,
    }
}

fn benchmark_scope() -> ScopeIds {
    ScopeIds {
        session_id: Some(SESSION_ID.into()),
        repo_id: Some(PROJECT_ROOT.into()),
        agent_id: Some("benchmark-agent".into()),
        user_id: None,
        task_id: None,
    }
}

fn list_request(limit: u32, cursor: Option<String>) -> ListObservationsRequest {
    ListObservationsRequest {
        scope_ids: benchmark_scope(),
        kinds: vec![ObservationKind::Command],
        since: None,
        until: None,
        limit: Some(limit),
        cursor,
        include_redacted: Some(false),
    }
}

fn retrieve_options() -> RetrieveOptions {
    RetrieveOptions {
        query: "authentication cache".into(),
        scope_ids: benchmark_scope(),
        token_budget: None,
        max_candidates: Some(20),
        include_redacted: Some(false),
        query_mode: None,
        exclude_session_ids: Vec::new(),
    }
}

fn seed_service(service: &KindlingService, count: usize) -> Result<(), BoxError> {
    for index in 0..count {
        service.append_observation(input(1_000_000 + index), Default::default())?;
    }
    Ok(())
}

async fn seed_client(client: &Client, count: usize) -> Result<(), BoxError> {
    for index in 0..count {
        client
            .append_observation(input(2_000_000 + index), None, None)
            .await?;
    }
    Ok(())
}

fn list_all_service(service: &KindlingService, limit: u32) -> Result<usize, BoxError> {
    let mut cursor = None;
    let mut rows = 0usize;
    loop {
        let page = service.list_observations(list_request(limit, cursor.take()))?;
        rows += page.observations.len();
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Ok(rows);
        }
    }
}

async fn list_all_client(
    client: &Client,
    limit: u32,
) -> Result<usize, kindling_client::ClientError> {
    let mut cursor = None;
    let mut rows = 0usize;
    loop {
        let page = client
            .list_observations(list_request(limit, cursor.take()))
            .await?;
        rows += page.observations.len();
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Ok(rows);
        }
    }
}

async fn concurrent_appends<A: Appender>(
    client: A,
    writers: usize,
    writes_per_task: usize,
) -> Result<Vec<Duration>, BoxError> {
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(writers));
    let tasks = (0..writers).map(|writer| {
        let client = client.clone();
        let barrier = barrier.clone();
        async move {
            barrier.wait().await;
            let mut samples = Vec::with_capacity(writes_per_task);
            for index in 0..writes_per_task {
                let started = Instant::now();
                client
                    .append_ordinary(3_000_000 + writer * writes_per_task + index)
                    .await?;
                samples.push(started.elapsed());
            }
            Ok(samples)
        }
    });
    Ok(join_all(tasks).await?.into_iter().flatten().collect())
}

fn measure_sync<F>(
    repetitions: usize,
    mut operation: F,
) -> Result<(Vec<Duration>, Duration, usize), BoxError>
where
    F: FnMut() -> Result<usize, BoxError>,
{
    let elapsed = Instant::now();
    let mut samples = Vec::with_capacity(repetitions);
    let mut rows = 0usize;
    for _ in 0..repetitions {
        let started = Instant::now();
        rows = rows.saturating_add(operation()?);
        samples.push(started.elapsed());
    }
    Ok((samples, elapsed.elapsed(), rows))
}

async fn measure_async<F, Fut, E>(
    repetitions: usize,
    mut operation: F,
) -> Result<(Vec<Duration>, Duration, usize), BoxError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<usize, E>>,
    E: Error + Send + Sync + 'static,
{
    let elapsed = Instant::now();
    let mut samples = Vec::with_capacity(repetitions);
    let mut rows = 0usize;
    for _ in 0..repetitions {
        let started = Instant::now();
        rows = rows.saturating_add(operation().await?);
        samples.push(started.elapsed());
    }
    Ok((samples, elapsed.elapsed(), rows))
}

fn directory_size(path: &Path) -> io::Result<u64> {
    let mut bytes = 0u64;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if metadata.is_dir() {
            bytes = bytes.saturating_add(directory_size(&entry.path())?);
        } else {
            bytes = bytes.saturating_add(metadata.len());
        }
    }
    Ok(bytes)
}

fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |metadata| metadata.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A background writer that never finishes on its own and holds `alive`
    /// until its task is dropped.
    async fn endless_writer(alive: tokio::sync::oneshot::Sender<()>) {
        let _alive = alive;
        loop {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    #[tokio::test]
    async fn beside_cancels_and_joins_the_background_when_the_foreground_fails() {
        let (alive, mut stopped) = tokio::sync::oneshot::channel::<()>();
        let result = beside(endless_writer(alive), async {
            Err::<(), BoxError>("ordinary append failed".into())
        })
        .await;
        assert_eq!(
            result.err().map(|error| error.to_string()).as_deref(),
            Some("ordinary append failed")
        );
        // Joined, not just signalled: the writer is gone before `beside`
        // returns, with no further polling of the runtime.
        assert_eq!(
            stopped.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        );
    }

    #[tokio::test]
    async fn beside_cancels_the_background_when_it_is_dropped() {
        let (alive, stopped) = tokio::sync::oneshot::channel::<()>();
        let cancelled = tokio::time::timeout(
            Duration::from_millis(20),
            beside(
                endless_writer(alive),
                std::future::pending::<Result<(), BoxError>>(),
            ),
        )
        .await;
        assert!(cancelled.is_err(), "the foreground never finishes");
        let writer = tokio::time::timeout(Duration::from_secs(5), stopped).await;
        assert!(
            matches!(writer, Ok(Err(_))),
            "the background writer outlived its dropped group future"
        );
    }

    #[tokio::test]
    async fn beside_returns_both_results_when_the_foreground_succeeds() {
        let (value, background) = beside(async { 7 }, async { Ok::<_, BoxError>("ordinary") })
            .await
            .expect("both sides succeed");
        assert_eq!((value, background), ("ordinary", 7));
    }

    /// Counts every write it is asked for. The write numbered `fail_at`
    /// fails at once; every other one takes `delay` and succeeds. A task
    /// left running after its workload returns keeps adding to `calls`, and
    /// each task holds a clone, so `Arc::strong_count(&calls)` is 1 only once
    /// every task has been dropped.
    #[derive(Clone)]
    struct FakeAppender {
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        fail_at: usize,
        delay: Duration,
    }

    impl FakeAppender {
        fn new(fail_at: usize, delay: Duration) -> Self {
            Self {
                calls: Default::default(),
                fail_at,
                delay,
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn live_tasks(&self) -> usize {
            std::sync::Arc::strong_count(&self.calls) - 1
        }

        async fn write(&self, number: usize) -> Result<(), BoxError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if number == self.fail_at {
                return Err(format!("write {number} failed").into());
            }
            tokio::time::sleep(self.delay).await;
            Ok(())
        }
    }

    impl Appender for FakeAppender {
        async fn append_ordinary(&self, index: usize) -> Result<(), BoxError> {
            self.write(index).await
        }

        async fn append_keyed(&self, event: &GenericEvent) -> Result<(), BoxError> {
            let number = event
                .key
                .strip_prefix("bench-key-")
                .and_then(|number| number.parse().ok())
                .expect("a KeySequence key");
            self.write(number).await
        }
    }

    #[tokio::test]
    async fn open_loop_stops_every_send_when_one_fails() {
        let appender = FakeAppender::new(0, Duration::ZERO);
        // 1000/s: the first send fails at once, the other 19 are scheduled
        // over the next 19 ms.
        let events = KeySequence::default().events(20);
        let result = open_loop(appender.clone(), 1000, events).await;
        assert_eq!(
            result.err().map(|error| error.to_string()).as_deref(),
            Some("write 0 failed")
        );
        // Joined, not just signalled: no task is left when `open_loop`
        // returns, with no further polling of the runtime.
        assert_eq!(appender.live_tasks(), 0, "sends outlived open_loop");
        let calls = appender.calls();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(appender.calls(), calls, "a stray send kept writing");
    }

    #[tokio::test]
    async fn concurrent_appends_stops_every_writer_when_one_fails() {
        // Writer 0's first write fails at once; the other writers have
        // 50 writes of 1 ms each still to send.
        let appender = FakeAppender::new(3_000_000, Duration::from_millis(1));
        let result = concurrent_appends(appender.clone(), 4, 50).await;
        assert_eq!(
            result.err().map(|error| error.to_string()).as_deref(),
            Some("write 3000000 failed")
        );
        assert_eq!(
            appender.live_tasks(),
            0,
            "writers outlived concurrent_appends"
        );
        let calls = appender.calls();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(appender.calls(), calls, "a stray writer kept writing");
    }

    #[tokio::test]
    async fn open_loop_stops_every_send_when_it_is_dropped() {
        // No write fails and each takes far longer than the timeout.
        let appender = FakeAppender::new(usize::MAX, Duration::from_secs(60));
        let events = KeySequence::default().events(5);
        let cancelled = tokio::time::timeout(
            Duration::from_millis(20),
            open_loop(appender.clone(), 1000, events),
        )
        .await;
        assert!(cancelled.is_err(), "the sends never finish");
        // A drop cannot wait: the aborted tasks are dropped at their next
        // await point, which a few yields reach.
        for _ in 0..100 {
            if appender.live_tasks() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(
            appender.live_tasks(),
            0,
            "sends outlived their dropped workload"
        );
    }

    #[tokio::test]
    async fn concurrent_appends_stops_every_writer_when_it_is_dropped() {
        let appender = FakeAppender::new(usize::MAX, Duration::from_secs(60));
        let cancelled = tokio::time::timeout(
            Duration::from_millis(20),
            concurrent_appends(appender.clone(), 4, 3),
        )
        .await;
        assert!(cancelled.is_err(), "the writers never finish");
        for _ in 0..100 {
            if appender.live_tasks() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(
            appender.live_tasks(),
            0,
            "writers outlived their dropped workload"
        );
    }

    #[tokio::test]
    async fn join_all_keeps_the_given_order_when_tasks_finish_out_of_order() {
        let tasks = [30u64, 0, 10].map(|delay| async move {
            tokio::time::sleep(Duration::from_millis(delay)).await;
            Ok::<_, BoxError>(delay)
        });
        assert_eq!(join_all(tasks).await.expect("all succeed"), [30, 0, 10]);
    }

    #[tokio::test]
    async fn workloads_return_every_sample_when_no_write_fails() {
        let appender = FakeAppender::new(usize::MAX, Duration::ZERO);
        let (samples, _) = open_loop(appender.clone(), 1000, KeySequence::default().events(7))
            .await
            .expect("open loop");
        assert_eq!(samples.len(), 7);
        let samples = concurrent_appends(appender.clone(), 3, 4)
            .await
            .expect("concurrent appends");
        assert_eq!(samples.len(), 12);
        assert_eq!(appender.calls(), 19);
        assert_eq!(appender.live_tasks(), 0);
    }

    #[test]
    fn outage_windows_take_a_tenth_and_never_exceed_the_samples() {
        let samples: Vec<Duration> = (0..25).map(Duration::from_micros).collect();
        let (early, late) = outage_windows(&samples);
        assert_eq!(early, &samples[..2]);
        assert_eq!(late, &samples[23..]);

        let one = [Duration::from_micros(7)];
        assert_eq!(outage_windows(&one), (&one[..], &one[..]));

        let (early, late) = outage_windows(&[]);
        assert!(early.is_empty() && late.is_empty());
    }

    fn delivered() -> AppendOutcome {
        let observation = serde_json::from_value(serde_json::json!({
            "id": "obs-1",
            "kind": "message",
            "content": "benchmark",
            "provenance": {},
            "ts": 1,
            "scopeIds": {},
            "redacted": false,
        }))
        .expect("observation");
        AppendOutcome::Delivered(Box::new(kindling_client::AppendResult {
            observation,
            deduplicated: false,
            redaction: kindling_types::RedactionEvidence::default(),
        }))
    }

    #[test]
    fn only_delivered_appends_are_samples() {
        let mut ordinary = DeliveredAppends::default();
        ordinary.record_unmeasured(&delivered());
        ordinary.record_unmeasured(&AppendOutcome::Spooled);
        ordinary.record(&delivered(), Duration::from_micros(300));
        ordinary.record(&AppendOutcome::Spooled, Duration::from_micros(5));
        ordinary.record(&delivered(), Duration::from_micros(400));

        let metric = ordinary.into_metric("ordinary-append-mixed", Duration::from_millis(1));
        assert_eq!(metric.operation_count, 2);
        assert_eq!(metric.latency.samples, 2);
        assert_eq!(metric.spooled, 2, "one warmup and one measured write");
        assert!(metric.latency.min_us >= 300.0, "{:?}", metric.latency);
    }

    /// The daemon group's warmup and timed writes go through the spooled
    /// client; with no daemon each one is spooled, so none is a sample.
    #[tokio::test]
    async fn spooled_append_warm_counts_spooled_writes_instead_of_timing_them() {
        let temp = tempfile::tempdir().expect("tempdir");
        let spooled = SpooledClient::new(
            unavailable_client(temp.path()),
            temp.path().join("spool.ndjson"),
        );
        let mut writes = DeliveredAppends::default();
        writes.warm_up(&spooled, 0..2).await.expect("warmup");
        let elapsed = writes.measure(&spooled, 2..5).await.expect("writes");

        let metric = writes.into_metric("spooled-append-warm", elapsed);
        assert_eq!(metric.operation_count, 0, "{metric:?}");
        assert_eq!(metric.latency.samples, 0, "{metric:?}");
        assert_eq!(metric.spooled, 5, "two warmup and three timed writes");
    }

    #[tokio::test]
    async fn smoke_report_exposes_early_and_late_outage_windows() {
        let report = run(Profile::from_name("smoke").expect("smoke profile"))
            .await
            .expect("smoke benchmark");
        let outage = report
            .groups
            .iter()
            .find(|group| group.name == "outage-recovery")
            .expect("outage group");
        let names: Vec<&str> = outage
            .metrics
            .iter()
            .map(|metric| metric.name.as_str())
            .collect();
        assert!(names.contains(&"spool-append-early"), "{names:?}");
        assert!(names.contains(&"spool-append-late"), "{names:?}");
    }
}
