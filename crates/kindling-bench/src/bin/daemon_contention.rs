//! Daemon read/write contention measurement (PERF-002).
//!
//! Starts a real `kindling serve` child process on an isolated kindling home,
//! seeds one project with a large corpus in which a common word appears in
//! most rows, and then measures, over the HTTP-over-UDS client path:
//!
//! - **idle**: hook-style observation appends and a small (rare-term) retrieve
//!   with no other load, and
//! - **contended**: the same appends and small retrieves while `--readers`
//!   tasks run broad retrieves for the common word back to back against the
//!   same project.
//!
//! Prints a JSON report with p50/p95/max per operation and phase. The child
//! daemon is stopped by its own PID; nothing outside the temp dirs is touched.
//!
//! ```text
//! cargo build --release -p eddacraft-kindling --bin kindling
//! cargo run --release -p kindling-bench --bin daemon_contention -- \
//!     --kindling-bin target/release/kindling
//! ```

use std::error::Error;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kindling_bench::cli::utf8_arg;
use kindling_bench::statistics::LatencySummary;
use kindling_client::{Client, ClientConfig, Spawner, Transport, EXPECTED_SCHEMA_VERSION};
use kindling_service::KindlingService;
use kindling_types::{ObservationInput, ObservationKind, RetrieveOptions, ScopeIds};
use serde::Serialize;

type BoxError = Box<dyn Error + Send + Sync>;

const PROJECT_ROOT: &str = "contention-project";
const COMMON_WORD: &str = "build";
const RARE_WORD: &str = "zebrafish";
/// The rare word is seeded in every row whose index is a multiple of this.
/// A corpus smaller than the stride seeds it in its last row instead, so the
/// small retrieve always has a match.
const RARE_STRIDE: usize = 2_000;

#[derive(Debug, Clone)]
struct Args {
    kindling_bin: PathBuf,
    rows: usize,
    common_percent: u32,
    readers: usize,
    phase_secs: u64,
    interval_ms: u64,
    home_dir: Option<PathBuf>,
}

impl Args {
    fn parse() -> Result<Self, BoxError> {
        let mut args = Args {
            kindling_bin: std::env::var_os("KINDLING_BIN")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("target/release/kindling")),
            rows: 120_000,
            common_percent: 60,
            readers: 2,
            phase_secs: 10,
            interval_ms: 20,
            home_dir: None,
        };
        // Path values stay OS strings; flags and numbers must be text.
        let mut it = std::env::args_os().skip(1);
        while let Some(flag) = it.next() {
            let flag = utf8_arg(&flag)?.to_owned();
            let mut value = || it.next().ok_or_else(|| format!("{flag} needs a value"));
            match flag.as_str() {
                "--kindling-bin" => args.kindling_bin = PathBuf::from(value()?),
                "--rows" => args.rows = utf8_arg(&value()?)?.parse()?,
                "--common-percent" => args.common_percent = utf8_arg(&value()?)?.parse()?,
                "--readers" => args.readers = utf8_arg(&value()?)?.parse()?,
                "--phase-secs" => args.phase_secs = utf8_arg(&value()?)?.parse()?,
                "--interval-ms" => args.interval_ms = utf8_arg(&value()?)?.parse()?,
                "--home-dir" => args.home_dir = Some(PathBuf::from(value()?)),
                "-h" | "--help" => {
                    println!(
                        "daemon_contention [--kindling-bin PATH] [--rows N] [--common-percent P] \
                         [--readers R] [--phase-secs S] [--interval-ms MS] [--home-dir DIR]"
                    );
                    std::process::exit(0);
                }
                other => return Err(format!("unknown flag {other}").into()),
            }
        }
        args.validate()
    }

    /// Reject settings that cannot exercise the reported workload: an empty
    /// corpus has no rows for either the broad or the rare-term retrieve.
    fn validate(self) -> Result<Self, BoxError> {
        if self.rows == 0 {
            return Err("--rows must be at least 1".into());
        }
        Ok(self)
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    rows: usize,
    common_percent: u32,
    readers: usize,
    phase_secs: u64,
    interval_ms: u64,
    seed_secs: f64,
    db_bytes: u64,
    phases: Vec<Phase>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Phase {
    name: String,
    append: LatencySummary,
    small_retrieve: LatencySummary,
    broad_retrieve: Option<LatencySummary>,
}

/// Stops the child daemon by its own PID when dropped.
struct DaemonChild(Child);

impl Drop for DaemonChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn main() -> Result<(), BoxError> {
    let mut args = Args::parse()?;
    args.kindling_bin = resolve_kindling_bin(&args.kindling_bin)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let report = runtime.block_on(run(args))?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

/// The daemon binary as a canonical absolute path. A relative `--kindling-bin`
/// resolves against the current directory, the same as the file check, so the
/// daemon is launched from the file that was checked: `Command` would look a
/// bare name such as `kindling` up on `PATH` instead.
fn resolve_kindling_bin(path: &Path) -> Result<PathBuf, BoxError> {
    let not_found = |why: String| -> BoxError {
        format!(
            "kindling binary not found at {} ({why}); build it with `cargo build --release -p \
             eddacraft-kindling --bin kindling` or pass --kindling-bin",
            path.display()
        )
        .into()
    };
    let resolved = std::fs::canonicalize(path).map_err(|e| not_found(e.to_string()))?;
    if !resolved.is_file() {
        return Err(not_found("not a file".into()));
    }
    Ok(resolved)
}

async fn run(args: Args) -> Result<Report, BoxError> {
    // The kindling home holds the (large) database; `--home-dir` picks where
    // it lives. The socket goes in its own short temp dir: the UDS path limit
    // is ~108 bytes.
    let home = match &args.home_dir {
        Some(dir) => tempfile::Builder::new().prefix("kc").tempdir_in(dir)?,
        None => tempfile::Builder::new().prefix("kc").tempdir()?,
    };
    let socket_dir = tempfile::Builder::new().prefix("kcs").tempdir()?;
    let socket = socket_dir.path().join("k.sock");

    let child = Command::new(&args.kindling_bin)
        .arg("serve")
        .arg("--kindling-home")
        .arg(home.path())
        .arg("--socket")
        .arg(&socket)
        .arg("--idle-timeout")
        .arg("3600")
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()?;
    let _daemon = DaemonChild(child);
    let client = attach_client(&socket);
    wait_ready(&client).await?;

    // Touch the project so the daemon creates and migrates its database, then
    // find the database path from the reported project id.
    client
        .append_observation(observation(0, "warmup"), None, None)
        .await?;
    let health = client.health().await?;
    let project_id = health
        .projects
        .first()
        .ok_or("daemon reported no project after the first write")?
        .clone();
    let db_path = home
        .path()
        .join("projects")
        .join(project_id)
        .join("kindling.db");

    let seed_started = Instant::now();
    let seed_args = args.clone();
    let seed_path = db_path.clone();
    tokio::task::spawn_blocking(move || seed(&seed_path, &seed_args)).await??;
    let seed_secs = seed_started.elapsed().as_secs_f64();
    eprintln!("seeded {} rows in {seed_secs:.1}s", args.rows);

    // Warm the page cache and the daemon's connections.
    for _ in 0..3 {
        client.retrieve(broad_query()).await?;
        client.retrieve(small_query()).await?;
    }

    let idle = phase(&client, &args, "idle", 0).await?;
    let contended = phase(&client, &args, "contended", args.readers).await?;

    Ok(Report {
        rows: args.rows,
        common_percent: args.common_percent,
        readers: args.readers,
        phase_secs: args.phase_secs,
        interval_ms: args.interval_ms,
        seed_secs,
        db_bytes: file_size(&db_path) + file_size(&db_path.with_extension("db-wal")),
        phases: vec![idle, contended],
    })
}

fn attach_client(socket: &Path) -> Client {
    Client::with_config(ClientConfig {
        socket_path: socket.to_path_buf(),
        port_path: socket.with_file_name("kindling.port"),
        project_root: PROJECT_ROOT.into(),
        expected_schema_version: EXPECTED_SCHEMA_VERSION,
        connect_timeout: Duration::from_secs(5),
        poll_interval: Duration::from_millis(10),
        // Attach only: the benchmark owns the daemon process.
        spawn: Spawner::custom(|| {
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                "daemon_contention attaches to its own child daemon only",
            ))
        }),
        transport: Transport::default(),
        spawn_log_path: None,
    })
}

async fn wait_ready(client: &Client) -> Result<(), BoxError> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match client.health().await {
            Ok(_) => return Ok(()),
            Err(err) if Instant::now() > deadline => return Err(err.into()),
            Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
}

/// Run one measurement phase: a paced appender and a paced small-retrieve task,
/// plus `readers` back-to-back broad retrieves.
async fn phase(
    client: &Client,
    args: &Args,
    name: &str,
    readers: usize,
) -> Result<Phase, BoxError> {
    let stop = Arc::new(AtomicBool::new(false));
    let interval = Duration::from_millis(args.interval_ms);

    let mut broad_tasks = Vec::new();
    for _ in 0..readers {
        let client = client.clone();
        let stop = Arc::clone(&stop);
        broad_tasks.push(tokio::spawn(async move {
            // Readers run through warm-up and past the phase end, so keep each
            // request's start and finish for `within_window` to filter.
            let mut samples = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                let started = Instant::now();
                client.retrieve(broad_query()).await?;
                samples.push((started, Instant::now()));
            }
            Ok::<_, BoxError>(samples)
        }));
    }
    // Let the broad readers saturate before measuring. Their warm-up requests
    // keep the load realistic but are not measured.
    if readers > 0 {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    let phase_started = Instant::now();
    let deadline = phase_started + Duration::from_secs(args.phase_secs);

    let append_client = client.clone();
    let appender = tokio::spawn(async move {
        let mut samples = Vec::new();
        let mut index = 10_000_000usize;
        while Instant::now() < deadline {
            index += 1;
            let started = Instant::now();
            append_client
                .append_observation(observation(index, "hook"), None, None)
                .await?;
            samples.push(started.elapsed());
            tokio::time::sleep(interval).await;
        }
        Ok::<_, BoxError>(samples)
    });

    let small_client = client.clone();
    let small = tokio::spawn(async move {
        let mut samples = Vec::new();
        while Instant::now() < deadline {
            let started = Instant::now();
            small_client.retrieve(small_query()).await?;
            samples.push(started.elapsed());
            tokio::time::sleep(interval).await;
        }
        Ok::<_, BoxError>(samples)
    });

    let append_samples = appender.await??;
    let small_samples = small.await??;
    let phase_ended = Instant::now();
    let elapsed = phase_ended - phase_started;
    stop.store(true, Ordering::Relaxed);

    let mut broad_timed = Vec::new();
    for task in broad_tasks {
        broad_timed.extend(task.await??);
    }
    let broad_samples = within_window(&broad_timed, phase_started, phase_ended);

    Ok(Phase {
        name: name.into(),
        append: LatencySummary::from_samples(&append_samples, elapsed),
        small_retrieve: LatencySummary::from_samples(&small_samples, elapsed),
        broad_retrieve: (readers > 0)
            .then(|| LatencySummary::from_samples(&broad_samples, elapsed)),
    })
}

/// Latencies of the requests that started and finished inside
/// `[start, end]`, the interval the throughput denominator covers. Warm-up
/// requests, and any still running when the phase ends, are left out of both
/// the latency distribution and the throughput count.
fn within_window(samples: &[(Instant, Instant)], start: Instant, end: Instant) -> Vec<Duration> {
    samples
        .iter()
        .filter(|&&(started, finished)| started >= start && finished <= end)
        .map(|&(started, finished)| finished - started)
        .collect()
}

/// Seed the project directly through the in-process service (fast, no HTTP).
fn seed(db_path: &Path, args: &Args) -> Result<(), BoxError> {
    let service = KindlingService::open(db_path)?;
    for index in 1..=args.rows {
        service.append_observation(seed_observation(index, args), Default::default())?;
    }
    Ok(())
}

fn seed_observation(index: usize, args: &Args) -> ObservationInput {
    let mut rng = XorShift::new(index as u64);
    let mut words = Vec::with_capacity(24);
    if rng.next() % 100 < u64::from(args.common_percent) {
        words.push(COMMON_WORD.to_string());
    }
    if index.is_multiple_of(RARE_STRIDE.min(args.rows)) {
        words.push(RARE_WORD.to_string());
    }
    for _ in 0..20 {
        words.push(format!("w{:04}", rng.next() % 5_000));
    }
    ObservationInput {
        id: None,
        kind: ObservationKind::Command,
        content: format!("seed {index}: {}", words.join(" ")),
        provenance: None,
        ts: None,
        scope_ids: scope(),
        redacted: None,
    }
}

fn observation(index: usize, tag: &str) -> ObservationInput {
    ObservationInput {
        id: None,
        kind: ObservationKind::ToolCall,
        content: format!("{tag} {index}: Edit src/lib.rs w0001 w0002"),
        provenance: None,
        ts: None,
        scope_ids: scope(),
        redacted: None,
    }
}

fn scope() -> ScopeIds {
    ScopeIds {
        session_id: Some("contention-session".into()),
        repo_id: Some(PROJECT_ROOT.into()),
        agent_id: None,
        user_id: None,
        task_id: None,
    }
}

fn broad_query() -> RetrieveOptions {
    query(COMMON_WORD)
}

fn small_query() -> RetrieveOptions {
    query(RARE_WORD)
}

fn query(text: &str) -> RetrieveOptions {
    RetrieveOptions {
        query: text.into(),
        scope_ids: ScopeIds {
            repo_id: Some(PROJECT_ROOT.into()),
            ..ScopeIds::default()
        },
        token_budget: None,
        max_candidates: Some(20),
        include_redacted: Some(false),
        query_mode: None,
        exclude_session_ids: Vec::new(),
    }
}

fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// Deterministic xorshift64* so the corpus is identical across runs.
struct XorShift(u64);

impl XorShift {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measured_window_keeps_only_requests_inside_the_phase() {
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let samples = [
            (at(0), at(100)),     // warm-up
            (at(450), at(550)),   // started during warm-up
            (at(500), at(600)),   // starts as the phase starts
            (at(700), at(800)),   // inside
            (at(1450), at(1500)), // ends as the phase ends
            (at(1480), at(1600)), // still running when the phase ends
        ];

        let measured = within_window(&samples, at(500), at(1500));

        assert_eq!(
            measured,
            [100, 100, 50].map(Duration::from_millis).to_vec(),
            "only requests that start and finish inside the phase count"
        );
    }

    fn args_with_rows(rows: usize) -> Args {
        Args {
            kindling_bin: PathBuf::from("kindling"),
            rows,
            common_percent: 60,
            readers: 2,
            phase_secs: 10,
            interval_ms: 20,
            home_dir: None,
        }
    }

    fn rare_rows(rows: usize) -> Vec<usize> {
        let args = args_with_rows(rows);
        (1..=rows)
            .filter(|&index| {
                seed_observation(index, &args)
                    .content
                    .split(' ')
                    .any(|word| word == RARE_WORD)
            })
            .collect()
    }

    #[test]
    fn every_nonempty_corpus_seeds_a_rare_match() {
        for rows in [1, 2, 1_999] {
            assert_eq!(
                rare_rows(rows),
                [rows],
                "a {rows}-row corpus seeds the rare word once, in its last row"
            );
        }
        for rows in [2_000, 2_001, 3_999, 4_000] {
            assert_eq!(rare_rows(rows).len(), rows / 2_000, "{rows} rows");
        }
    }

    #[test]
    fn default_corpus_keeps_the_rare_word_every_2000_rows() {
        let rare = rare_rows(120_000);
        assert_eq!(rare.len(), 60);
        assert!(rare.iter().all(|index| index % 2_000 == 0));
    }

    #[test]
    fn an_empty_corpus_is_rejected() {
        let err = args_with_rows(0).validate().unwrap_err().to_string();
        assert!(err.contains("--rows"), "{err}");
        assert!(args_with_rows(1).validate().is_ok());
    }

    #[test]
    fn a_bare_binary_name_resolves_to_the_file_that_was_checked() {
        // Unit tests run from the crate directory, so `Cargo.toml` is a bare
        // name for a file there. `Command` would look a bare name up on
        // `PATH`; the resolved path must name the checked file instead.
        let resolved = resolve_kindling_bin(Path::new("Cargo.toml")).unwrap();
        let expected =
            std::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
                .unwrap();
        assert!(resolved.is_absolute(), "{}", resolved.display());
        assert_eq!(resolved, expected);
    }

    #[test]
    fn a_missing_or_non_file_binary_is_rejected() {
        for path in ["no-such-dir/kindling", "src"] {
            let err = resolve_kindling_bin(Path::new(path))
                .unwrap_err()
                .to_string();
            assert!(err.contains("kindling binary not found at"), "{err}");
            assert!(err.contains(path), "{err}");
        }
    }
}
