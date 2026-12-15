#![cfg(feature = "spool")]
//! Cross-process spool lock, drain budget, dead-letter and loss counters
//! (#346, slice 346b).
//!
//! The multi-process cases re-run this test binary as a child: `child_role`
//! is a no-op test unless `SPOOL_LOCK_ROLE` is set, in which case it plays
//! that role and prints one `RESULT <json>` line (or `READY` for a holder).
//!
//! Tests that need a daemon use a mock daemon on a Unix socket and are
//! `cfg(unix)`. The rest use no daemon at all and also run on Windows.

#[path = "spool_support.rs"]
mod support;

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use kindling_client::spool::{AppendOutcome, SpoolConfig, SpoolEntry, SpooledClient};
use kindling_client::{Client, ClientConfig, Spawner};
use kindling_types::{ObservationInput, ObservationKind, ScopeIds};
use serde_json::{json, Value};

const PROJECT: &str = "/tmp/kindling-spool-lock-test/project";

const ROLE_ENV: &str = "SPOOL_LOCK_ROLE";
const PATH_ENV: &str = "SPOOL_LOCK_PATH";
const SOCKET_ENV: &str = "SPOOL_LOCK_SOCKET";
const COUNT_ENV: &str = "SPOOL_LOCK_COUNT";
const TAG_ENV: &str = "SPOOL_LOCK_TAG";
const PIDFILE_ENV: &str = "SPOOL_LOCK_PIDFILE";

// --- helpers ----------------------------------------------------------------

/// The spool's longest `<spool>.lock` wait (`SPOOL_LOCK_WAIT` in
/// `spool.rs`). A call that waited it out in full took at least this long.
#[cfg(unix)]
const SPOOL_LOCK_WAIT: Duration = Duration::from_millis(500);

fn message_input(id: &str) -> ObservationInput {
    ObservationInput {
        id: Some(id.to_string()),
        kind: ObservationKind::Message,
        content: format!("content of {id}"),
        provenance: None,
        ts: None,
        scope_ids: ScopeIds {
            session_id: Some("s1".to_string()),
            repo_id: Some(PROJECT.to_string()),
            ..Default::default()
        },
        redacted: None,
    }
}

fn entry(id: &str) -> SpoolEntry {
    SpoolEntry {
        input: message_input(id),
        capsule_id: None,
        validate: None,
        spooled_at: None,
    }
}

fn write_spool(path: &Path, ids: &[String]) {
    let mut f = std::fs::File::create(path).unwrap();
    for id in ids {
        f.write_all(serde_json::to_string(&entry(id)).unwrap().as_bytes())
            .unwrap();
        f.write_all(b"\n").unwrap();
    }
}

/// Ids of the parseable entries in an NDJSON spool (or dead-letter) file.
fn file_ids(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .map(|v| v["input"]["id"].as_str().unwrap().to_string())
        .collect()
}

/// The exact bytes of a spool file, or `None` when it does not exist.
///
/// Comparing snapshots catches a torn or malformed write that [`file_ids`]
/// would skip, because it keeps only the lines that parse (#561).
fn snapshot(path: &Path) -> Option<Vec<u8>> {
    match std::fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => panic!("read {}: {err}", path.display()),
    }
}

/// Assert that `path` still matches `before`, byte for byte (or is still
/// absent).
#[track_caller]
fn assert_untouched(path: &Path, before: &Option<Vec<u8>>, what: &str) {
    let after = snapshot(path);
    let show = |s: &Option<Vec<u8>>| match s {
        None => "<absent>".to_string(),
        Some(bytes) => format!("{:?}", String::from_utf8_lossy(bytes)),
    };
    assert!(
        after == *before,
        "{what}: {} changed\nbefore: {}\nafter:  {}",
        path.display(),
        show(before),
        show(&after),
    );
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s: OsString = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// Open a lock file the way the library does and take it, as another process
/// would.
fn hold_lock(path: &Path) -> std::fs::File {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .unwrap();
    file.try_lock().expect("test takes the lock");
    file
}

fn locked_config(spool: &Path) -> SpoolConfig {
    SpoolConfig::new(spool).with_process_lock(true)
}

fn down_client(spool: &Path) -> Client {
    support::down_client(with_suffix(spool, ".nope.sock"), PROJECT)
}

#[cfg(unix)]
fn mock_client(socket: &Path) -> Client {
    Client::with_config(ClientConfig {
        socket_path: socket.to_path_buf(),
        port_path: PathBuf::from("unused.port"),
        project_root: PROJECT.to_string(),
        expected_schema_version: support::schema_version_u32(),
        connect_timeout: Duration::from_millis(500),
        poll_interval: Duration::from_millis(10),
        spawn: Spawner::custom(|| Err(std::io::Error::other("no spawn in tests"))),
        transport: kindling_client::Transport::Uds,
        spawn_log_path: None,
    })
}

/// Count of each id in `ids`.
fn tally(ids: &[String]) -> HashMap<String, usize> {
    let mut map = HashMap::new();
    for id in ids {
        *map.entry(id.clone()).or_insert(0) += 1;
    }
    map
}

// --- child processes --------------------------------------------------------

/// How long a child may take to finish what the parent waits for: print
/// `READY`, or print its `RESULT` and exit. Every role here needs a few
/// seconds at most, so this only turns a wedged child into a test failure
/// instead of a hung test run (#517).
const CHILD_DEADLINE: Duration = Duration::from_secs(60);

fn child_command(role: &str, spool: &Path) -> Command {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["child_role", "--exact", "--nocapture", "--test-threads=1"])
        .env(ROLE_ENV, role)
        .env(PATH_ENV, spool)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    cmd
}

/// A child process that is killed and reaped when dropped, so a test that
/// fails or times out never leaves one running (#517).
///
/// A thread reads the child's stdout and hands each line over a channel, so
/// the parent can wait for output with a deadline. The thread keeps reading
/// until every holder of the pipe closes it, which keeps the pipe drained.
struct ChildProc {
    child: Child,
    lines: Receiver<String>,
}

impl ChildProc {
    fn spawn(cmd: &mut Command) -> Self {
        use std::io::{BufRead, BufReader};

        let mut child = cmd.spawn().unwrap();
        let stdout = child.stdout.take().expect("child stdout is piped");
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let line = String::from_utf8_lossy(&buf).into_owned();
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Self { child, lines }
    }

    #[cfg(unix)]
    fn id(&self) -> u32 {
        self.child.id()
    }

    /// Wait for `READY`.
    #[cfg(unix)]
    fn wait_ready(&mut self) {
        self.wait_ready_within(CHILD_DEADLINE);
    }

    /// Wait up to `within` for the child to print `READY`. Panics (and the
    /// drop kills the child) if it exits or times out first.
    #[cfg(unix)]
    fn wait_ready_within(&mut self, within: Duration) {
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                // libtest prints "test child_role ... " on the same line first.
                Ok(line) if line.trim_end().ends_with("READY") => return,
                Ok(_) => {}
                Err(RecvTimeoutError::Disconnected) => panic!("child exited before READY"),
                Err(RecvTimeoutError::Timeout) => {
                    panic!("child printed no READY within {within:?}")
                }
            }
        }
    }

    /// Wait for the child to exit and return its `RESULT` json.
    fn result(self) -> Value {
        self.result_within(CHILD_DEADLINE)
    }

    /// Wait up to `within` for the child to print its `RESULT` line and
    /// exit, then return the `RESULT` json. Panics (and the drop kills the
    /// child) if it times out first.
    ///
    /// Reading stops at the `RESULT` line (or when stdout closes), not at
    /// end of file: a process the child spawned may still hold the pipe. On
    /// Windows a spawned process inherits every inheritable handle of its
    /// parent, which includes the child's own stdout pipe even when its own
    /// stdout is null, so end of file waits for that process to exit (#616).
    /// The child's exit does not depend on it, so the exit wait is what
    /// proves the child finished.
    fn result_within(mut self, within: Duration) -> Value {
        let deadline = Instant::now() + within;
        let mut stdout = String::new();
        let result = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    stdout.push_str(&line);
                    // libtest prints "test child_role ... " on the same line first.
                    if let Some((_, json)) = line.split_once("RESULT ") {
                        break Some(json.trim_end().to_string());
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break None,
                Err(RecvTimeoutError::Timeout) => {
                    panic!("child did not finish within {within:?}: {stdout}")
                }
            }
        };
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "child did not exit within {within:?}: {stdout}"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(status.success(), "child failed ({status}): {stdout}");
        let json = result.unwrap_or_else(|| panic!("child printed no RESULT: {stdout}"));
        serde_json::from_str(&json).unwrap()
    }

    /// Kill the child (SIGKILL on unix) and reap it.
    #[cfg(unix)]
    fn kill(mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}

impl Drop for ChildProc {
    fn drop(&mut self) {
        // Errors mean the child already exited and was reaped.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Force-kill a process by pid: a grandchild the test does not own as a
/// [`Child`].
fn kill_pid(pid: &str) {
    if cfg!(unix) {
        let _ = Command::new("kill").args(["-9", pid]).status();
    } else {
        let _ = Command::new("taskkill").args(["/F", "/PID", pid]).status();
    }
}

/// Spawn a `sleeper` grandchild with the given stdout and record its pid in
/// the `SPOOL_LOCK_PIDFILE` file.
fn spawn_sleeper(exe: &Path, spool: &Path, pidfile: &Path, stdout: Stdio) -> std::io::Result<()> {
    let sleeper = Command::new(exe)
        .args(["child_role", "--exact", "--nocapture", "--test-threads=1"])
        .env(ROLE_ENV, "sleeper")
        .env(PATH_ENV, spool)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(Stdio::null())
        .spawn()?;
    std::fs::write(pidfile, sleeper.id().to_string())
}

fn run_child(role: &str, spool: &Path, envs: &[(&str, String)]) -> Value {
    let mut cmd = child_command(role, spool);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    ChildProc::spawn(&mut cmd).result()
}

/// The entry point of every child process. A no-op unless `SPOOL_LOCK_ROLE`
/// is set.
#[test]
fn child_role() {
    let Ok(role) = std::env::var(ROLE_ENV) else {
        return;
    };
    let spool = PathBuf::from(std::env::var(PATH_ENV).unwrap());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let result = runtime.block_on(play(&role, &spool));
    println!("RESULT {result}");
    std::io::stdout().flush().unwrap();
    std::process::exit(0);
}

fn role_client(spool: &Path) -> Client {
    match std::env::var(SOCKET_ENV) {
        #[cfg(unix)]
        Ok(socket) => mock_client(Path::new(&socket)),
        _ => down_client(spool),
    }
}

async fn play(role: &str, spool: &Path) -> Value {
    let count: usize = std::env::var(COUNT_ENV)
        .ok()
        .and_then(|c| c.parse().ok())
        .unwrap_or(1);
    let tag = std::env::var(TAG_ENV).unwrap_or_else(|_| "x".to_string());
    match role {
        "append" => {
            let client = SpooledClient::with_config(role_client(spool), locked_config(spool));
            let (mut delivered, mut spooled, mut errors) = (0, 0, 0);
            let started = Instant::now();
            for i in 0..count {
                match client
                    .append_observation(message_input(&format!("{tag}-{i}")), None, None)
                    .await
                {
                    Ok(AppendOutcome::Delivered(_)) => delivered += 1,
                    Ok(AppendOutcome::Spooled) => spooled += 1,
                    Err(_) => errors += 1,
                }
            }
            let elapsed_ms = started.elapsed().as_millis() as u64;
            let loss = client.loss_counters().await;
            json!({
                "delivered": delivered,
                "spooled": spooled,
                "errors": errors,
                "elapsedMs": elapsed_ms,
                "lost": loss.lost,
            })
        }
        "flush" => {
            let client = SpooledClient::with_config(role_client(spool), locked_config(spool));
            match client.flush().await {
                Ok(report) => json!({ "replayed": report.replayed, "remaining": report.remaining }),
                Err(err) => json!({ "error": err.to_string() }),
            }
        }
        "flush_spawns" => {
            // A daemon spawn during a drain: the spawned process must not
            // inherit the drain lock.
            let pidfile = PathBuf::from(std::env::var(PIDFILE_ENV).unwrap());
            let exe = std::env::current_exe().unwrap();
            let spool_for_sleeper = spool.to_path_buf();
            let config = ClientConfig {
                socket_path: with_suffix(spool, ".nope.sock"),
                port_path: with_suffix(spool, ".nope.port"),
                project_root: PROJECT.to_string(),
                expected_schema_version: support::schema_version_u32(),
                connect_timeout: Duration::from_millis(200),
                poll_interval: Duration::from_millis(10),
                spawn: Spawner::custom(move || {
                    spawn_sleeper(&exe, &spool_for_sleeper, &pidfile, Stdio::null())
                }),
                transport: Default::default(),
                spawn_log_path: None,
            };
            let client =
                SpooledClient::with_config(Client::with_config(config), locked_config(spool));
            let report = client.flush().await.expect("flush");
            json!({ "replayed": report.replayed, "remaining": report.remaining })
        }
        "hold_locks" => {
            let _lock = hold_lock(&with_suffix(spool, ".lock"));
            let _drain = hold_lock(&with_suffix(spool, ".drain.lock"));
            println!("READY");
            std::io::stdout().flush().unwrap();
            tokio::time::sleep(Duration::from_secs(60)).await;
            json!({})
        }
        "spawn_stdout_holder" => {
            // Leave a process holding this child's stdout pipe after the
            // child exits, as an inherited handle does on Windows (#616).
            let pidfile = PathBuf::from(std::env::var(PIDFILE_ENV).unwrap());
            let exe = std::env::current_exe().unwrap();
            spawn_sleeper(&exe, spool, &pidfile, Stdio::inherit()).expect("spawn sleeper");
            json!({ "spawned": true })
        }
        "linger" => {
            // Print the RESULT, signal that it is out, then keep running
            // well past any deadline the parent sets (#615).
            println!("RESULT {}", json!({ "lingering": true }));
            std::io::stdout().flush().unwrap();
            let pidfile = PathBuf::from(std::env::var(PIDFILE_ENV).unwrap());
            std::fs::write(pidfile, std::process::id().to_string()).unwrap();
            tokio::time::sleep(Duration::from_secs(20)).await;
            json!({})
        }
        "sleeper" => {
            tokio::time::sleep(Duration::from_secs(20)).await;
            json!({})
        }
        other => panic!("unknown role {other}"),
    }
}

// --- tests without a daemon (also run on Windows) ---------------------------

/// N processes × M appends with no daemon: every line lands, none torn, no id
/// repeated.
#[test]
fn concurrent_appends_without_a_daemon_keep_every_line() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");
    const PROCS: usize = 4;
    const EACH: usize = 25;

    let children: Vec<ChildProc> = (0..PROCS)
        .map(|p| {
            ChildProc::spawn(
                child_command("append", &spool)
                    .env(COUNT_ENV, EACH.to_string())
                    .env(TAG_ENV, format!("p{p}")),
            )
        })
        .collect();
    for child in children {
        let result = child.result();
        assert_eq!(result["spooled"], json!(EACH), "{result}");
    }

    let raw = std::fs::read_to_string(&spool).unwrap();
    let lines: Vec<&str> = raw.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!(lines.len(), PROCS * EACH);
    let ids = file_ids(&spool);
    assert_eq!(ids.len(), PROCS * EACH, "every line parses");
    let tallies = tally(&ids);
    assert_eq!(tallies.len(), PROCS * EACH, "no id repeated");
}

/// Whether process `pid` is still running.
#[cfg(unix)]
fn alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

/// A wedged child fails the parent by the deadline instead of hanging it, and
/// is killed rather than left running (#517). `sleeper` prints nothing and
/// exits only after 20 s, so it neither prints `READY` nor exits in time.
#[cfg(unix)]
#[test]
fn wedged_child_fails_by_its_deadline_and_is_killed() {
    use std::panic::{catch_unwind, AssertUnwindSafe};

    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");
    let within = Duration::from_millis(200);

    let mut child = ChildProc::spawn(&mut child_command("sleeper", &spool));
    let pid = child.id();
    let started = Instant::now();
    let waited = catch_unwind(AssertUnwindSafe(move || child.wait_ready_within(within)));
    assert!(waited.is_err(), "wait_ready returned without READY");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "READY wait hung"
    );
    assert!(!alive(pid), "child {pid} still running after READY timeout");

    let child = ChildProc::spawn(&mut child_command("sleeper", &spool));
    let pid = child.id();
    let started = Instant::now();
    let waited = catch_unwind(AssertUnwindSafe(move || child.result_within(within)));
    assert!(waited.is_err(), "result returned before the child exited");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "exit wait hung"
    );
    assert!(!alive(pid), "child {pid} still running after exit timeout");
}

/// A child that prints its `RESULT` but keeps running fails the parent by the
/// deadline in the exit wait, and is killed (#615). `linger` writes its
/// pidfile only after its `RESULT` is out, so by the time the parent starts
/// waiting the read can end at once and the exit wait is what runs out.
#[cfg(unix)]
#[test]
fn child_running_past_its_result_fails_by_its_deadline_and_is_killed() {
    use std::panic::{catch_unwind, AssertUnwindSafe};

    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");
    let pidfile = dir.path().join("linger.pid");

    let child = ChildProc::spawn(child_command("linger", &spool).env(PIDFILE_ENV, &pidfile));
    let pid = child.id();
    let spawned = Instant::now();
    while !pidfile.exists() {
        assert!(
            spawned.elapsed() < CHILD_DEADLINE,
            "linger printed no RESULT"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    let started = Instant::now();
    let waited = catch_unwind(AssertUnwindSafe(move || {
        child.result_within(Duration::from_millis(200))
    }));
    let elapsed = started.elapsed();
    let panic = waited.expect_err("result returned before the child exited");
    let message = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap_or_default();
    assert!(
        message.contains("did not exit"),
        "expected the exit wait to time out: {message}"
    );
    assert!(elapsed < Duration::from_secs(10), "exit wait hung");
    assert!(!alive(pid), "child {pid} still running after exit timeout");
}

/// The parent takes a child's `RESULT` once the child exits, even while a
/// process the child spawned still holds the child's stdout pipe open, as an
/// inherited handle does on Windows (#616). The holder lives 20 s, so a wait
/// for end of file would run out the 10 s deadline.
#[test]
fn result_does_not_wait_for_a_process_holding_the_child_stdout() {
    use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};

    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");
    let pidfile = dir.path().join("holder.pid");

    let child =
        ChildProc::spawn(child_command("spawn_stdout_holder", &spool).env(PIDFILE_ENV, &pidfile));
    let waited = catch_unwind(AssertUnwindSafe(move || {
        child.result_within(Duration::from_secs(10))
    }));
    if let Ok(pid) = std::fs::read_to_string(&pidfile) {
        kill_pid(pid.trim());
    }
    let result = waited.unwrap_or_else(|panic| resume_unwind(panic));
    assert_eq!(result["spawned"], json!(true), "{result}");
}

/// A `.lock` held by another process bounds the append at about 500 ms, and
/// the event, which could not be written safely, is counted lost.
///
/// The lower bound proves the append waited for the lock. The upper bound
/// only rules out an unbounded wait, so it leaves room for a loaded host
/// (#469).
#[test]
fn held_lock_bounds_the_append_and_counts_it_lost() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");
    let _held = hold_lock(&with_suffix(&spool, ".lock"));
    let before = snapshot(&spool);

    let result = run_child("append", &spool, &[]);
    let elapsed = result["elapsedMs"].as_u64().unwrap();
    assert_eq!(result["errors"], json!(1), "{result}");
    assert_eq!(result["lost"], json!(1), "{result}");
    assert!(
        (450..5_000).contains(&elapsed),
        "append waited {elapsed} ms for the lock"
    );
    assert_eq!(before, None);
    assert_untouched(&spool, &before, "nothing written unlocked");
    assert_eq!(SpooledClient::loss_counters_from_path(&spool).lost, 1);
}

/// SIGKILL of a lock holder releases both locks: the next process appends and
/// drains without waiting.
///
/// A held `.lock` would end the append in a counted loss after its wait,
/// never in a spooled event, so the outcome proves the release. The timing
/// rules out a wait on the free lock: a full one takes [`SPOOL_LOCK_WAIT`].
#[cfg(unix)]
#[test]
fn killed_lock_holder_releases_its_locks() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");

    let mut holder = ChildProc::spawn(&mut child_command("hold_locks", &spool));
    holder.wait_ready();
    holder.kill(); // SIGKILL on unix

    let result = run_child("append", &spool, &[]);
    assert_eq!(result["spooled"], json!(1), "{result}");
    assert_eq!(result["errors"], json!(0), "{result}");
    assert_eq!(result["lost"], json!(0), "{result}");
    let elapsed = result["elapsedMs"].as_u64().unwrap();
    assert!(
        u128::from(elapsed) < SPOOL_LOCK_WAIT.as_millis(),
        "append took {elapsed} ms"
    );
    assert!(with_suffix(&spool, ".drain.lock").exists());
    hold_lock(&with_suffix(&spool, ".drain.lock"));
}

/// A daemon spawned during a drain does not inherit the drain lock (files are
/// opened close-on-exec).
#[test]
fn spawned_process_does_not_inherit_the_drain_lock() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");
    let pidfile = dir.path().join("sleeper.pid");
    write_spool(&spool, &["backlog-0".to_string()]);

    let result = run_child(
        "flush_spawns",
        &spool,
        &[(PIDFILE_ENV, pidfile.display().to_string())],
    );
    assert_eq!(result["remaining"], json!(1), "{result}");
    let pid = std::fs::read_to_string(&pidfile).expect("the spawner ran");

    // The drainer has exited; its spawned child is still running.
    let drain_lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(with_suffix(&spool, ".drain.lock"))
        .expect("the drainer created the drain lock");
    let free = drain_lock.try_lock();

    kill_pid(pid.trim());
    assert!(
        free.is_ok(),
        "spawned process holds the drain lock: {free:?}"
    );
}

/// A lock path that cannot be opened fails open: the append is still spooled
/// and the failure is recorded.
#[tokio::test]
async fn unopenable_lock_path_fails_open() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");
    std::fs::create_dir(with_suffix(&spool, ".lock")).unwrap();

    let client = SpooledClient::with_config(down_client(&spool), locked_config(&spool));
    let outcome = client
        .append_observation(message_input("fail-open"), None, None)
        .await
        .expect("fail open: append still allowed");
    assert!(matches!(outcome, AppendOutcome::Spooled));
    assert_eq!(file_ids(&spool), vec!["fail-open".to_string()]);
    let status = client.spool_status().await.unwrap();
    let error = status.last_error.unwrap_or_default();
    assert!(error.contains("lock"), "last_error: {error}");

    // A drain never rewrites the spool without the lock.
    let before = snapshot(&spool);
    client.flush().await.unwrap();
    assert_untouched(&spool, &before, "no rewrite without the lock");
}

/// Loss counters add up across processes: one lost append (held lock) in one
/// process, one quarantined line in another.
#[test]
fn loss_counters_add_up_across_processes() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");

    let held = hold_lock(&with_suffix(&spool, ".lock"));
    let before = snapshot(&spool);
    let lost = run_child("append", &spool, &[(TAG_ENV, "lost".to_string())]);
    assert_eq!(lost["lost"], json!(1), "{lost}");
    assert_eq!(before, None);
    assert_untouched(&spool, &before, "nothing written unlocked");
    drop(held);

    write_spool(&spool, &["kept".to_string()]);
    std::fs::OpenOptions::new()
        .append(true)
        .open(&spool)
        .unwrap()
        .write_all(b"{not json\n")
        .unwrap();
    let flushed = run_child("flush", &spool, &[]);
    assert_eq!(flushed["remaining"], json!(1), "{flushed}");

    let counters = SpooledClient::loss_counters_from_path(&spool);
    assert_eq!(counters.lost, 1);
    assert_eq!(counters.quarantined, 1);
    assert_eq!(counters.dead_lettered, 0);
}

// --- tests with a mock daemon (unix sockets) --------------------------------

#[cfg(unix)]
mod mock {
    use super::*;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::{Arc, Mutex};

    #[derive(Default, Clone)]
    pub struct Behaviour {
        /// Added before answering each observation post.
        pub delay: Duration,
        /// Ids answered with this HTTP status instead of 201.
        pub reject: HashMap<String, u16>,
        /// Hold the first recorded observation post until `release` is sent.
        pub gate_first: bool,
        /// Never answer `GET /v1/health` (hold the connection for a minute).
        pub stall_health: bool,
    }

    pub struct MockDaemon {
        pub socket: PathBuf,
        /// Every observation id posted, in arrival order.
        pub received: Arc<Mutex<Vec<String>>>,
        /// Receives each posted id as it arrives.
        pub posted: Receiver<String>,
        release: Sender<()>,
        _dir: tempfile::TempDir,
    }

    impl MockDaemon {
        pub fn start(behaviour: Behaviour) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("mock.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let received = Arc::new(Mutex::new(Vec::new()));
            let (posted_tx, posted) = channel();
            let (release, release_rx) = channel::<()>();
            let release_rx = Arc::new(Mutex::new(Some(release_rx)));
            let shared = received.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else { break };
                    let behaviour = behaviour.clone();
                    let shared = shared.clone();
                    let posted_tx = posted_tx.clone();
                    let release_rx = release_rx.clone();
                    std::thread::spawn(move || {
                        serve(stream, &behaviour, &shared, &posted_tx, &release_rx)
                    });
                }
            });
            Self {
                socket,
                received,
                posted,
                release,
                _dir: dir,
            }
        }

        pub fn release(&self) {
            let _ = self.release.send(());
        }

        pub fn received(&self) -> Vec<String> {
            self.received.lock().unwrap().clone()
        }

        pub fn wait_posted(&self) -> String {
            self.posted
                .recv_timeout(Duration::from_secs(10))
                .expect("a post reached the mock daemon")
        }
    }

    fn serve(
        mut stream: UnixStream,
        behaviour: &Behaviour,
        received: &Mutex<Vec<String>>,
        posted: &Sender<String>,
        release: &Mutex<Option<Receiver<()>>>,
    ) {
        let request = read_http_request(&mut stream);
        let first_line = request.lines().next().unwrap_or("");
        if first_line.starts_with("GET /v1/health") {
            if behaviour.stall_health {
                std::thread::sleep(Duration::from_secs(60));
                return;
            }
            let body = format!(
                r#"{{"version":"test","schemaVersion":{},"supportedKinds":[],"storagePath":"/tmp","kindRegistry":[],"projects":[]}}"#,
                support::schema_version_u32()
            );
            write_http(&mut stream, "200 OK", &body);
            return;
        }
        // An unknown or incomplete request is dropped, not answered with a
        // 4xx: the client must see it as a connectivity failure, never as a
        // rejection it would dead-letter.
        if !first_line.starts_with("POST /v1/observations") {
            return;
        }
        let body = request.split("\r\n\r\n").nth(1).unwrap_or("");
        let Some(id) = serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|v| v["id"].as_str().map(str::to_string))
        else {
            return;
        };
        // Decide "first" under the same lock as the append, so the post
        // recorded first is the one held at the gate. A separate claim after
        // the append would let a later arrival take the gate.
        let first = {
            let mut received = received.lock().unwrap();
            received.push(id.clone());
            received.len() == 1
        };
        let _ = posted.send(id.clone());
        if behaviour.gate_first && first {
            // Only the first recorded post takes the receiver; it waits for
            // release.
            let gate = release.lock().unwrap().take();
            if let Some(gate) = gate {
                let _ = gate.recv();
            }
        }
        std::thread::sleep(behaviour.delay);
        if let Some(status) = behaviour.reject.get(&id) {
            write_http(
                &mut stream,
                &format!("{status} Rejected"),
                r#"{"error":"rejected by mock"}"#,
            );
            return;
        }
        let body = format!(
            r#"{{"id":"{id}","kind":"message","content":"x","provenance":{{}},"ts":1,"scopeIds":{{}},"redacted":false,"deduplicated":false,"redaction":{{"count":0,"classes":[]}}}}"#
        );
        write_http(&mut stream, "201 Created", &body);
    }

    fn read_http_request(stream: &mut UnixStream) -> String {
        use std::io::Read;

        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        loop {
            match stream.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
                // A signal (SIGCHLD from the child processes other tests
                // spawn) is not the end of the request.
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
            if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
                let len = headers
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if buf.len() >= end + 4 + len {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    fn write_http(stream: &mut UnixStream, status: &str, body: &str) {
        let resp = format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(resp.as_bytes());
        let _ = stream.flush();
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }
}

#[cfg(unix)]
use mock::{Behaviour, MockDaemon};

#[cfg(unix)]
fn socket_env(daemon: &MockDaemon) -> (&'static str, String) {
    (SOCKET_ENV, daemon.socket.display().to_string())
}

#[cfg(unix)]
fn backlog(prefix: &str, n: usize) -> Vec<String> {
    (0..n).map(|i| format!("{prefix}-{i}")).collect()
}

/// An append storm while another process drains slowly: the drain leader
/// replays the backlog once, the appenders deliver their own events directly,
/// and every id reaches the daemon exactly once.
#[cfg(unix)]
#[test]
fn append_storm_during_a_slow_drain_stores_each_id_once() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");
    let old = backlog("backlog", 10);
    write_spool(&spool, &old);
    let daemon = MockDaemon::start(Behaviour {
        delay: Duration::from_millis(30),
        ..Default::default()
    });

    let drainer = ChildProc::spawn(child_command("flush", &spool).env(SOCKET_ENV, &daemon.socket));
    daemon.wait_posted(); // the drain is under way

    const PROCS: usize = 4;
    const EACH: usize = 5;
    let appenders: Vec<ChildProc> = (0..PROCS)
        .map(|p| {
            ChildProc::spawn(
                child_command("append", &spool)
                    .env(SOCKET_ENV, &daemon.socket)
                    .env(COUNT_ENV, EACH.to_string())
                    .env(TAG_ENV, format!("storm{p}")),
            )
        })
        .collect();
    for child in appenders {
        let result = child.result();
        assert_eq!(result["errors"], json!(0), "{result}");
    }
    let drained = drainer.result();
    assert_eq!(drained["replayed"], json!(10), "{drained}");

    let received = tally(&daemon.received());
    let mut expected: Vec<String> = old.clone();
    for p in 0..PROCS {
        expected.extend((0..EACH).map(|i| format!("storm{p}-{i}")));
    }
    for id in &expected {
        assert_eq!(received.get(id), Some(&1), "{id} reached the daemon once");
    }
    assert_eq!(received.len(), expected.len());
    assert!(file_ids(&spool).is_empty(), "spool drained");
}

/// Two drainers at once: the second finds the drain lock taken and skips, so
/// each entry is replayed once.
#[cfg(unix)]
#[test]
fn two_concurrent_drainers_replay_each_entry_once() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");
    let old = backlog("two", 5);
    write_spool(&spool, &old);
    let daemon = MockDaemon::start(Behaviour {
        gate_first: true,
        ..Default::default()
    });

    let first = ChildProc::spawn(child_command("flush", &spool).env(SOCKET_ENV, &daemon.socket));
    daemon.wait_posted(); // first drainer holds its first replay at the gate

    let second = run_child("flush", &spool, &[socket_env(&daemon)]);
    assert_eq!(second["replayed"], json!(0), "{second}");

    daemon.release();
    let first = first.result();
    assert_eq!(first["replayed"], json!(5), "{first}");
    assert_eq!(daemon.received(), old, "each entry replayed once, in order");
    assert!(file_ids(&spool).is_empty());
}

/// With the drain lock held elsewhere and the daemon healthy, an append
/// delivers its event directly instead of spooling it behind the backlog.
#[cfg(unix)]
#[test]
fn drain_lock_loser_delivers_directly() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");
    let old = backlog("held", 3);
    write_spool(&spool, &old);
    let daemon = MockDaemon::start(Behaviour::default());
    let _drain = hold_lock(&with_suffix(&spool, ".drain.lock"));
    let before = snapshot(&spool);

    let result = run_child(
        "append",
        &spool,
        &[socket_env(&daemon), (TAG_ENV, "direct".to_string())],
    );
    assert_eq!(result["delivered"], json!(1), "{result}");
    assert_eq!(daemon.received(), vec!["direct-0".to_string()]);
    assert_eq!(file_ids(&spool), old, "backlog untouched");
    assert_untouched(&spool, &before, "backlog untouched");
}

/// SIGKILL of a process in the middle of a drain releases the drain lock: the
/// next drainer replays the backlog.
#[cfg(unix)]
#[test]
fn killed_drainer_releases_the_drain_lock() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");
    let old = backlog("killed", 3);
    write_spool(&spool, &old);
    let daemon = MockDaemon::start(Behaviour {
        gate_first: true,
        ..Default::default()
    });

    let drainer = ChildProc::spawn(child_command("flush", &spool).env(SOCKET_ENV, &daemon.socket));
    daemon.wait_posted();
    drainer.kill();
    daemon.release();

    let result = run_child("flush", &spool, &[socket_env(&daemon)]);
    assert_eq!(result["replayed"], json!(3), "{result}");
    assert!(file_ids(&spool).is_empty());
}

/// The healthy path with an empty spool takes no lock and creates no file.
#[cfg(unix)]
#[tokio::test]
async fn healthy_empty_spool_creates_no_lock_files() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");
    let daemon = MockDaemon::start(Behaviour::default());
    let client = SpooledClient::with_config(mock_client(&daemon.socket), locked_config(&spool));

    let outcome = client
        .append_observation(message_input("healthy"), None, None)
        .await
        .unwrap();
    assert!(matches!(outcome, AppendOutcome::Delivered(_)));
    let files: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(
        files.is_empty(),
        "no spool, lock or sidecar file: {files:?}"
    );
}

/// A drain budget bounds the opportunistic drain: no replay starts once the
/// budget is spent, the new event is durable, and the spool shrinks.
///
/// The bound is checked by counting replays, not by timing the call, so a
/// loaded host cannot fail it (#469). The mock answers each replay after
/// `delay`, so replay `k` (from 0) starts at least `k * delay` after the
/// budget clock starts. The drain checks the budget before each replay, so
/// it can start at most `ceil(budget / delay)` of them. Without the budget it
/// would replay the whole backlog.
#[cfg(unix)]
#[tokio::test]
async fn drain_budget_bounds_the_append_and_keeps_progress() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");
    let old = backlog("slow", 20);
    write_spool(&spool, &old);
    let delay = Duration::from_millis(100);
    let budget = Duration::from_millis(300);
    let daemon = MockDaemon::start(Behaviour {
        delay,
        ..Default::default()
    });
    let client = SpooledClient::with_config(
        mock_client(&daemon.socket),
        locked_config(&spool).with_drain_budget(budget),
    );

    let outcome = client
        .append_observation(message_input("budget-new"), None, None)
        .await
        .expect("append");
    assert!(matches!(outcome, AppendOutcome::Spooled), "{outcome:?}");

    let left = file_ids(&spool);
    let delivered = daemon.received();
    let max_replays = budget.as_millis().div_ceil(delay.as_millis()) as usize;
    assert!(max_replays < old.len(), "the budget cuts the drain short");
    assert!(
        delivered.len() <= max_replays,
        "the drain started {} replays; a {budget:?} budget admits at most {max_replays}",
        delivered.len()
    );
    assert!(!delivered.is_empty(), "the drain made progress");
    assert!(left.len() < old.len() + 1, "spool shrank: {}", left.len());
    assert_eq!(left.last().map(String::as_str), Some("budget-new"));
    assert_eq!(delivered.len() + left.len(), old.len() + 1);
}

/// A poison head entry (rejected by the daemon) moves to the dead-letter file
/// after three failed attempts; later entries and each new event are still
/// delivered or spooled, never failed.
#[cfg(unix)]
#[tokio::test]
async fn poison_head_is_dead_lettered_after_three_failures() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");
    write_spool(
        &spool,
        &[
            "poison".to_string(),
            "after-1".to_string(),
            "after-2".to_string(),
        ],
    );
    let daemon = MockDaemon::start(Behaviour {
        reject: HashMap::from([("poison".to_string(), 500)]),
        ..Default::default()
    });
    let client = SpooledClient::with_config(mock_client(&daemon.socket), locked_config(&spool));

    for i in 1..=2 {
        let outcome = client
            .append_observation(message_input(&format!("new-{i}")), None, None)
            .await
            .expect("a replay error never fails the append");
        assert!(matches!(outcome, AppendOutcome::Spooled), "{outcome:?}");
    }
    let outcome = client
        .append_observation(message_input("new-3"), None, None)
        .await
        .expect("third append");
    assert!(
        matches!(outcome, AppendOutcome::Delivered(_)),
        "{outcome:?}"
    );

    let received = daemon.received();
    let delivered: Vec<&str> = received
        .iter()
        .map(String::as_str)
        .filter(|id| *id != "poison")
        .collect();
    assert_eq!(delivered, ["after-1", "after-2", "new-1", "new-2", "new-3"]);
    assert_eq!(received.iter().filter(|id| *id == "poison").count(), 3);
    assert!(file_ids(&spool).is_empty());

    let dead = with_suffix(&spool, ".dead.ndjson");
    assert_eq!(file_ids(&dead), vec!["poison".to_string()]);
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&dead).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert_eq!(client.loss_counters().await.dead_lettered, 1);
    assert_eq!(
        SpooledClient::loss_counters_from_path(&spool).dead_lettered,
        1
    );
}

/// A 4xx rejection is the entry's fault: it is dead-lettered at once.
#[cfg(unix)]
#[tokio::test]
async fn client_error_rejection_is_dead_lettered_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");
    write_spool(&spool, &["bad".to_string(), "good".to_string()]);
    let daemon = MockDaemon::start(Behaviour {
        reject: HashMap::from([("bad".to_string(), 422)]),
        ..Default::default()
    });
    let client = SpooledClient::with_config(mock_client(&daemon.socket), locked_config(&spool));

    let outcome = client
        .append_observation(message_input("fresh"), None, None)
        .await
        .expect("append");
    assert!(
        matches!(outcome, AppendOutcome::Delivered(_)),
        "{outcome:?}"
    );
    assert_eq!(daemon.received(), ["bad", "good", "fresh"]);
    assert_eq!(
        file_ids(&with_suffix(&spool, ".dead.ndjson")),
        vec!["bad".to_string()]
    );
    assert!(file_ids(&spool).is_empty());
}

/// A daemon that is up but overloaded (`502`, `503`, `504`) is not the
/// entry's fault: the drain stops without counting a failure, so repeated
/// flushes never dead-letter a valid entry (#346).
#[cfg(unix)]
#[tokio::test]
async fn overloaded_daemon_never_dead_letters_an_entry() {
    for status in [502u16, 503, 504] {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool.ndjson");
        let queued = vec!["busy".to_string(), "after".to_string()];
        write_spool(&spool, &queued);
        let daemon = MockDaemon::start(Behaviour {
            reject: HashMap::from([("busy".to_string(), status)]),
            ..Default::default()
        });
        let client = SpooledClient::with_config(mock_client(&daemon.socket), locked_config(&spool));

        for attempt in 1..=4 {
            let report = client
                .flush()
                .await
                .unwrap_or_else(|e| panic!("{status} flush {attempt} must not fail: {e}"));
            assert_eq!(report.replayed, 0, "{status} flush {attempt}");
            assert_eq!(report.remaining, 2, "{status} flush {attempt}");
        }

        assert_eq!(file_ids(&spool), queued, "{status}: entries kept in order");
        assert!(
            !with_suffix(&spool, ".dead.ndjson").exists(),
            "{status}: nothing dead-lettered"
        );
        assert_eq!(client.loss_counters().await.dead_lettered, 0, "{status}");
        let sidecar = std::fs::read_to_string(with_suffix(&spool, ".status.json")).unwrap();
        assert!(
            !sidecar.contains("replayFailures"),
            "{status}: no failure counted: {sidecar}"
        );
        assert_eq!(
            daemon.received(),
            vec!["busy".to_string(); 4],
            "{status}: the drain stops at the busy head each time"
        );
    }
}

/// The entry sanitizer runs on what is written to the spool, and only there:
/// a delivered observation never passes through it.
#[cfg(unix)]
#[tokio::test]
async fn entry_sanitizer_runs_only_on_spooled_entries() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let config = locked_config(&spool).with_entry_sanitizer(Arc::new(
        move |input: &mut ObservationInput| {
            counted.fetch_add(1, Ordering::SeqCst);
            input.content = input.content.replace("hunter2", "[masked]");
        },
    ));

    let daemon = MockDaemon::start(Behaviour::default());
    let healthy = SpooledClient::with_config(mock_client(&daemon.socket), config.clone());
    let mut input = message_input("healthy");
    input.content = "password hunter2".to_string();
    let outcome = healthy.append_observation(input, None, None).await.unwrap();
    assert!(
        matches!(outcome, AppendOutcome::Delivered(_)),
        "{outcome:?}"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "delivered path not sanitized"
    );

    let down = SpooledClient::with_config(down_client(&spool), config);
    let mut input = message_input("down");
    input.content = "password hunter2".to_string();
    let outcome = down.append_observation(input, None, None).await.unwrap();
    assert!(matches!(outcome, AppendOutcome::Spooled), "{outcome:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let on_disk = std::fs::read_to_string(&spool).unwrap();
    assert!(on_disk.contains("password [masked]"), "{on_disk}");
    assert!(!on_disk.contains("hunter2"), "{on_disk}");
}

/// `spool_after_failure` spools without sending anything, assigns an id when
/// the caller left none, and records the cause as the last error.
#[cfg(unix)]
#[tokio::test]
async fn spool_after_failure_makes_no_request() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");
    let daemon = MockDaemon::start(Behaviour::default());
    let client = SpooledClient::with_config(mock_client(&daemon.socket), locked_config(&spool));

    let cause = kindling_client::ClientError::Unavailable("lookup found no daemon".to_string());
    let mut input = message_input("unused");
    input.id = None;
    let outcome = client
        .spool_after_failure(input, None, Some(true), &cause)
        .await
        .expect("spooled");
    assert!(matches!(outcome, AppendOutcome::Spooled), "{outcome:?}");
    assert!(daemon.received().is_empty(), "no request was sent");

    let ids = file_ids(&spool);
    assert_eq!(ids.len(), 1);
    assert!(!ids[0].is_empty(), "an id was assigned");
    let status = client.spool_status().await.unwrap();
    assert_eq!(status.pending_count, 1);
    assert!(
        status
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("lookup found no daemon")),
        "{status:?}"
    );
}

// --- deadline-bound appends (#346 review F1) ---------------------------------

/// How late a deadline-bound append may return: the file I/O after its last
/// check, plus generous room for scheduling delay on a loaded host (#469).
/// A test using it must rule out a behaviour that would take much longer than
/// `within + DEADLINE_SLACK`: a stalled request, or a budget set well past it.
#[cfg(unix)]
const DEADLINE_SLACK: Duration = Duration::from_secs(1);

/// Run a deadline-bound append, failing (not hanging) if it ignores the
/// deadline. Returns the outcome and how long the call took.
#[cfg(unix)]
async fn append_by(
    client: &SpooledClient,
    id: &str,
    within: Duration,
) -> (
    Result<AppendOutcome, kindling_client::spool::SpoolError>,
    Duration,
) {
    let started = Instant::now();
    let outcome = tokio::time::timeout(
        Duration::from_secs(10),
        client.append_observation_with_deadline(message_input(id), None, None, started + within),
    )
    .await
    .expect("the append returned within 10 s");
    (outcome, started.elapsed())
}

/// A daemon that never answers `/health` while a backlog waits: the append
/// gives up on the probe in time to spool the event before its deadline,
/// even though the client's own request timeout is 30 s.
#[cfg(unix)]
#[tokio::test]
async fn deadline_bounds_an_append_when_health_stalls() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");
    let old = backlog("stalled", 2);
    write_spool(&spool, &old);
    let daemon = MockDaemon::start(Behaviour {
        stall_health: true,
        ..Default::default()
    });
    let client = SpooledClient::with_config(
        mock_client(&daemon.socket),
        locked_config(&spool).with_drain_budget(Duration::from_secs(5)),
    );

    let within = Duration::from_secs(1);
    let (outcome, elapsed) = append_by(&client, "after-stall", within).await;
    assert!(elapsed < within + DEADLINE_SLACK, "append took {elapsed:?}");
    assert!(matches!(outcome, Ok(AppendOutcome::Spooled)), "{outcome:?}");
    let mut expected = old.clone();
    expected.push("after-stall".to_string());
    assert_eq!(file_ids(&spool), expected);
    assert!(daemon.received().is_empty());
}

/// Replays that never get an answer, with no drain budget configured: the
/// deadline stops the drain, and the event is spooled behind the backlog.
#[cfg(unix)]
#[tokio::test]
async fn deadline_bounds_a_stalled_drain() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");
    let old = backlog("slow", 3);
    write_spool(&spool, &old);
    let daemon = MockDaemon::start(Behaviour {
        delay: Duration::from_secs(20),
        ..Default::default()
    });
    let client = SpooledClient::with_config(mock_client(&daemon.socket), locked_config(&spool));

    let within = Duration::from_secs(1);
    let (outcome, elapsed) = append_by(&client, "behind-slow", within).await;
    assert!(elapsed < within + DEADLINE_SLACK, "append took {elapsed:?}");
    assert!(matches!(outcome, Ok(AppendOutcome::Spooled)), "{outcome:?}");
    let mut expected = old.clone();
    expected.push("behind-slow".to_string());
    assert_eq!(file_ids(&spool), expected, "nothing unconfirmed is removed");
}

/// Every lock wait is capped at the time left: with `<spool>.lock` held by
/// another process and the daemon down, the append returns by its deadline
/// (the event is counted lost) instead of waiting 100 ms + 500 ms.
///
/// An uncapped spool-lock wait takes at least [`SPOOL_LOCK_WAIT`], so that is
/// the bound. A short deadline leaves most of it for a loaded host (#469).
#[cfg(unix)]
#[tokio::test]
async fn deadline_caps_the_lock_waits() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");
    write_spool(&spool, &backlog("held", 1));
    let _held = hold_lock(&with_suffix(&spool, ".lock"));
    let before = snapshot(&spool);
    let client = SpooledClient::with_config(down_client(&spool), locked_config(&spool));

    let within = Duration::from_millis(50);
    let (outcome, elapsed) = append_by(&client, "lock-held", within).await;
    assert!(elapsed < SPOOL_LOCK_WAIT, "append took {elapsed:?}");
    assert!(outcome.is_err(), "{outcome:?}");
    assert_eq!(file_ids(&spool), ["held-0"]);
    assert_untouched(&spool, &before, "nothing written unlocked");
}

/// Too little time for a request: the event is spooled with no request,
/// with or without a backlog.
#[cfg(unix)]
#[tokio::test]
async fn deadline_inside_the_reserve_spools_without_a_request() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool.ndjson");
    let daemon = MockDaemon::start(Behaviour::default());
    let client = SpooledClient::with_config(mock_client(&daemon.socket), locked_config(&spool));

    let within = Duration::from_millis(100);
    let (outcome, elapsed) = append_by(&client, "no-time", within).await;
    assert!(elapsed < within + DEADLINE_SLACK, "append took {elapsed:?}");
    assert!(matches!(outcome, Ok(AppendOutcome::Spooled)), "{outcome:?}");
    let (outcome, _) = append_by(&client, "no-time-2", within).await;
    assert!(matches!(outcome, Ok(AppendOutcome::Spooled)), "{outcome:?}");
    assert!(daemon.received().is_empty(), "no request was sent");
    assert_eq!(file_ids(&spool), ["no-time", "no-time-2"]);
}
