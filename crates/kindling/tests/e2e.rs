//! End-to-end tests driving the real `kindling` binary's hook surface against an
//! in-process daemon over a temp Unix socket.
//!
//! Each test:
//!   - starts a `kindling-server` daemon on a temp socket + temp kindling home;
//!   - runs `CARGO_BIN_EXE_kindling hook <type>` with stdin = the hook JSON and
//!     env `KINDLING_SOCK` (socket override) + `KINDLING_REPO_ROOT` (forces the
//!     project root, so DB routing is deterministic) + a pinned `TZ`;
//!   - asserts daemon DB state and/or the binary's stdout, and that every hook
//!     exits 0 (even on malformed stdin).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use kindling_store::{project_db_path, SqliteKindlingStore};
use kindling_types::{
    Capsule, CapsuleStatus, Observation, ObservationKind, Pin, PinTargetType, ScopeIds,
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// The fixed project root used by every test. `KINDLING_REPO_ROOT` is set to
/// this and the hook `cwd` is set to this, so `project_root(cwd)` returns it and
/// the daemon routes to a single deterministic per-project DB.
const REPO_ROOT: &str = "/tmp/kindling-hook-e2e/repo";
const SESSION: &str = "sess-e2e";
/// Bound for a single hook dispatch. A hung hook must fail the test with a
/// bounded error, not stall the suite.
const HOOK_TIMEOUT: Duration = Duration::from_secs(30);

/// A running in-process daemon on a temp socket with a temp kindling home.
struct Daemon {
    socket_path: PathBuf,
    kindling_home: PathBuf,
    _home: TempDir,
    handle: tokio::task::JoinHandle<Result<(), kindling_server::ServerError>>,
}

impl Daemon {
    async fn start() -> Self {
        let home = tempfile::tempdir().unwrap();
        let socket_path = home.path().join("k.sock");
        Self::start_in(socket_path, home).await
    }

    /// Start a daemon on a specific socket, with its own fresh kindling home.
    /// The caller owns the socket path's lifetime (the outage tests keep
    /// `home` alive for the test). Used to bring the daemon back on the same
    /// socket the outage hooks pointed at, so a destination-bound spool replays.
    async fn start_on(socket_path: PathBuf) -> Self {
        Self::start_in(socket_path, tempfile::tempdir().unwrap()).await
    }

    /// Serve on `socket_path` with `home` as the kindling home, and open
    /// `REPO_ROOT`'s database before returning ([`Self::warm_project`]).
    ///
    /// A capture hook caps its session-capsule lookup at 500 ms and its whole
    /// run at 4.5 s, so Claude Code is never stalled. A fresh daemon opens a
    /// project's database (creating the schema) on the project's first
    /// request, and on a loaded CI runner that open can take longer than the
    /// lookup's cap. A hook that raced it would then store its event
    /// unattached, or spool it, and the test would see a degraded outcome it
    /// did not ask for (#631). The tests that exercise those degraded paths
    /// stall the daemon on purpose.
    async fn start_in(socket_path: PathBuf, home: TempDir) -> Self {
        let home_path = home.path().to_path_buf();
        let config = kindling_server::ServerConfig {
            socket_path: socket_path.clone(),
            kindling_home: home_path.clone(),
            pid_path: home_path.join("k.pid"),
            port_path: home_path.join("k.port"),
            idle_timeout: Duration::from_secs(3600),
            transport: kindling_server::Transport::default(),
        };
        let handle = tokio::spawn(async move { kindling_server::serve(config).await });
        wait_for_socket(&socket_path).await;
        let daemon = Self {
            socket_path,
            kindling_home: home_path,
            _home: home,
            handle,
        };
        daemon.warm_project().await;
        daemon
    }

    /// Open the project DB the daemon routed to for `REPO_ROOT`.
    fn open_store(&self) -> SqliteKindlingStore {
        let path = project_db_path(&self.kindling_home, REPO_ROOT);
        SqliteKindlingStore::open(&path).expect("open project db")
    }

    /// Run the hook binary for `hook_type` with `stdin_json` piped in. Returns
    /// (exit_ok, stdout). Always sets the socket/repo-root/TZ env.
    async fn run_hook(&self, hook_type: &str, stdin_json: &str) -> (bool, String) {
        let (ok, stdout, _stderr) = self
            .run_hook_on(&self.socket_path, hook_type, stdin_json)
            .await;
        (ok, stdout)
    }

    /// [`Self::run_hook`] against `socket_path` (e.g. a fault-injecting proxy in
    /// front of this daemon). Returns (exit_ok, stdout, stderr).
    async fn run_hook_on(
        &self,
        socket_path: &Path,
        hook_type: &str,
        stdin_json: &str,
    ) -> (bool, String, String) {
        self.run_hook_args_on(socket_path, &[hook_type], stdin_json)
            .await
    }

    /// [`Self::run_hook_on`] with every argument after `hook` given, such as
    /// `["--agent", "codex", "post-tool-use"]`. Returns (exit_ok, stdout,
    /// stderr).
    async fn run_hook_args_on(
        &self,
        socket_path: &Path,
        args: &[&str],
        stdin_json: &str,
    ) -> (bool, String, String) {
        let exe = env!("CARGO_BIN_EXE_kindling");
        let child = Command::new(exe)
            .arg("hook")
            .args(args)
            // A test HOME, so a hook spool (#346) never lands in the real one.
            .env("HOME", &self.kindling_home)
            .env("KINDLING_SOCK", socket_path)
            .env("KINDLING_REPO_ROOT", REPO_ROOT)
            .env("TZ", "UTC")
            .env_remove("KINDLING_MAX_CONTEXT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Kill the child on drop so a timed-out hook is cleaned up, not leaked.
            .kill_on_drop(true)
            .spawn()
            .expect("spawn kindling-hook");

        let output = output_within(child, stdin_json.as_bytes(), HOOK_TIMEOUT)
            .await
            .unwrap_or_else(|| panic!("hook {args:?} timed out after {HOOK_TIMEOUT:?}"));
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        record_hook_stderr(&stderr);
        (output.status.success(), stdout, stderr)
    }

    /// Make the daemon open `REPO_ROOT`'s database with one capsule lookup,
    /// as a hook's first request would, with no time limit.
    async fn warm_project(&self) {
        let mut config = kindling_client::ClientConfig::defaults().expect("client config");
        config.socket_path = self.socket_path.clone();
        config.project_root = REPO_ROOT.to_string();
        config.spawn = kindling_client::Spawner::custom(|| {
            Err(std::io::Error::other("e2e: never spawn a daemon"))
        });
        kindling_client::Client::with_config(config)
            .get_open_capsule("warm-up")
            .await
            .expect("warm the project database");
    }

    async fn join(self) {
        // Detach: the daemon stays up for the process; just drop the handle's
        // ownership by aborting at test end.
        self.handle.abort();
    }
}

impl Drop for Daemon {
    /// Stop the daemon task when a test panics before [`Daemon::join`], so a
    /// failed [`retry_on_hook_budget`] attempt leaves no daemon running while
    /// the next attempt starts its own.
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// A child that never reads its stdin and never exits must not hang the
/// harness: writing more than a pipe buffer to it blocks, so the write has to
/// sit under the same deadline as the wait (#398).
#[cfg(unix)]
#[tokio::test]
async fn output_within_bounds_a_stdin_write_the_child_never_reads() {
    let child = Command::new("sleep")
        .arg("30")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn sleep");
    let input = vec![b'x'; 1 << 20];

    let start = Instant::now();
    let output = output_within(child, &input, Duration::from_millis(500)).await;
    let elapsed = start.elapsed();

    assert!(output.is_none(), "a child that never exits must time out");
    assert!(
        elapsed < Duration::from_secs(5),
        "the deadline must cover the stdin write: took {elapsed:?}"
    );
}

/// Write `input` to `child`'s stdin, close it, and collect the child's output,
/// all under one `limit`. Returns `None` on timeout; the child must be spawned
/// with `kill_on_drop(true)`, so dropping it then kills it.
///
/// The write runs alongside the wait rather than before it: a child that
/// doesn't read its stdin would otherwise block the write, outside any
/// deadline, once the input fills the pipe (#398).
async fn output_within(
    mut child: tokio::process::Child,
    input: &[u8],
    limit: Duration,
) -> Option<std::process::Output> {
    let mut stdin = child.stdin.take().expect("child stdin");
    let feed = async move {
        // A hook may exit without reading stdin (an unknown hook type returns
        // before the read), so the write can race its exit and fail with
        // BrokenPipe. That is not a failure: the exit status and output are
        // what the tests assert (#327).
        match stdin.write_all(input).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {}
            Err(e) => panic!("write stdin: {e:?}"),
        }
        // Dropping stdin here closes it, so the child's read_to_end completes.
    };
    let run = async move {
        let ((), output) = tokio::join!(feed, child.wait_with_output());
        output.expect("await child")
    };
    tokio::time::timeout(limit, run).await.ok()
}

async fn wait_for_socket(socket_path: &Path) {
    for _ in 0..400 {
        if socket_path.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("daemon socket never appeared: {}", socket_path.display());
}

/// Stderr lines the hook prints only when it ran out of one of its own time
/// budgets (`crates/kindling/src/hook/mod.rs` and the spool in
/// `kindling-client`). Under CPU starvation on a CI runner a hook can hit
/// these with nothing else wrong (#631):
/// - the 500 ms `CAPSULE_LOOKUP_TIMEOUT`, which stores the observation
///   unattached;
/// - the 4.5 s `CAPTURE_DEADLINE`, spent before the spool or the direct
///   append finished;
/// - a spooled append's request cut off near that deadline.
const HOOK_BUDGET_SIGNALS: [&str; 4] = [
    "looking up the session capsule: timed out after",
    "budget is spent",
    "the direct append timed out after",
    "no answer before the append deadline",
];

/// How many times [`retry_on_hook_budget`] runs a scenario before it gives up.
const HOOK_BUDGET_ATTEMPTS: usize = 3;

tokio::task_local! {
    /// The stderr of every hook run by the current [`retry_on_hook_budget`]
    /// attempt.
    static HOOK_STDERR: std::sync::Arc<std::sync::Mutex<Vec<String>>>;
}

/// Keep a hook's stderr for [`retry_on_hook_budget`]. A no-op outside one.
fn record_hook_stderr(stderr: &str) {
    let _ = HOOK_STDERR.try_with(|log| log.lock().unwrap().push(stderr.to_string()));
}

/// The first [`HOOK_BUDGET_SIGNALS`] entry any of `stderrs` contains.
fn hook_budget_signal(stderrs: &[String]) -> Option<&'static str> {
    HOOK_BUDGET_SIGNALS
        .into_iter()
        .find(|signal| stderrs.iter().any(|stderr| stderr.contains(signal)))
}

/// Run `scenario` (which starts its own daemon and temp dirs) and rerun it
/// from scratch only when it panicked **and** one of its hooks reported that
/// it ran out of its own time budget ([`HOOK_BUDGET_SIGNALS`]). That is CPU
/// starvation on a loaded runner, not a regression (#631). Any other failure
/// is re-raised at once, so a real regression is never retried away. After
/// [`HOOK_BUDGET_ATTEMPTS`] budget failures the last panic is re-raised.
///
/// Every retry is logged to stderr, so flakes stay visible in CI logs.
async fn retry_on_hook_budget<F, Fut>(name: &str, scenario: F)
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    for attempt in 1..=HOOK_BUDGET_ATTEMPTS {
        let log = std::sync::Arc::default();
        let result = tokio::spawn(HOOK_STDERR.scope(std::sync::Arc::clone(&log), scenario())).await;
        let Err(err) = result else { return };
        let panic = err
            .try_into_panic()
            .unwrap_or_else(|err| panic!("{name}: attempt {attempt} did not finish: {err}"));
        let stderrs = log.lock().unwrap().clone();
        let Some(signal) = hook_budget_signal(&stderrs) else {
            std::panic::resume_unwind(panic);
        };
        if attempt == HOOK_BUDGET_ATTEMPTS {
            eprintln!(
                "[e2e retry] {name}: attempt {attempt}/{HOOK_BUDGET_ATTEMPTS} failed and a hook \
                 ran out of its budget ({signal:?}); giving up"
            );
            std::panic::resume_unwind(panic);
        }
        eprintln!(
            "[e2e retry] {name}: attempt {attempt}/{HOOK_BUDGET_ATTEMPTS} failed and a hook ran \
             out of its budget ({signal:?}); rerunning with a fresh daemon and dirs (#631)"
        );
    }
}

/// A scenario that fails while a hook reports its budget is rerun, and the
/// failure is re-raised after [`HOOK_BUDGET_ATTEMPTS`] attempts.
#[tokio::test]
async fn hook_budget_failure_is_retried_then_fails() {
    for signal in HOOK_BUDGET_SIGNALS {
        let runs = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = std::sync::Arc::clone(&runs);
        let outcome = tokio::spawn(retry_on_hook_budget("budget-probe", move || {
            let counter = std::sync::Arc::clone(&counter);
            async move {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                record_hook_stderr(&format!("[kindling] PostToolUse warning: {signal} 500ms"));
                panic!("forced assertion failure");
            }
        }))
        .await;
        assert!(
            outcome.unwrap_err().is_panic(),
            "{signal}: the failure is re-raised"
        );
        assert_eq!(
            runs.load(std::sync::atomic::Ordering::SeqCst),
            HOOK_BUDGET_ATTEMPTS,
            "{signal}: rerun up to the limit"
        );
    }
}

/// A scenario that fails once on a hook budget and then passes is green.
#[tokio::test]
async fn hook_budget_failure_then_pass_is_green() {
    let runs = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&runs);
    retry_on_hook_budget("budget-probe", move || {
        let counter = std::sync::Arc::clone(&counter);
        async move {
            if counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                record_hook_stderr("[kindling] PostToolUse error: observation lost: the hook spool failed and the hook's 4.5s budget is spent");
                panic!("forced assertion failure");
            }
        }
    })
    .await;
    assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 2);
}

/// A failure with no budget signal in any hook's stderr is not retried.
#[tokio::test]
async fn plain_assertion_failure_is_not_retried() {
    let runs = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&runs);
    let outcome = tokio::spawn(retry_on_hook_budget("plain-probe", move || {
        let counter = std::sync::Arc::clone(&counter);
        async move {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            record_hook_stderr("[kindling] PostToolUse spooled: daemon unreachable or too slow");
            panic!("forced assertion failure");
        }
    }))
    .await;
    assert!(outcome.unwrap_err().is_panic(), "the failure is re-raised");
    assert_eq!(
        runs.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "not retried"
    );
}

/// The budget signals the retry keys on are still what the hook and the spool
/// print. The capsule-lookup one is checked against a real hook by
/// `capture_abandons_a_stalled_capsule_lookup_and_still_stores`.
#[test]
fn hook_budget_signals_match_the_product_messages() {
    let read = |path: &str| {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
    };
    let hook = read("src/hook/mod.rs");
    let spool = read("../kindling-client/src/spool.rs");
    assert!(hook.contains("looking up the session capsule: {error}"));
    assert!(hook.contains("Err(_) => format!(\"timed out after {limit:?}\")"));
    assert!(hook.contains("budget is spent"));
    assert!(hook.contains("the direct append timed out after"));
    assert!(spool.contains("no answer before the append deadline"));
}

fn repo_scope() -> ScopeIds {
    ScopeIds {
        repo_id: Some(REPO_ROOT.to_string()),
        ..Default::default()
    }
}

/// (a) Capture hooks land observation rows with the expected shape.
#[tokio::test]
async fn post_tool_use_lands_observation() {
    let daemon = Daemon::start().await;

    let ctx = json!({
        "session_id": SESSION,
        "cwd": REPO_ROOT,
        "tool_name": "Bash",
        "tool_input": { "command": "cargo build --workspace" },
        "tool_result": { "exitCode": 0 },
    });
    let (ok, stdout) = daemon.run_hook("post-tool-use", &ctx.to_string()).await;
    assert!(ok, "hook should exit 0");
    assert!(
        stdout.is_empty(),
        "capture hook prints nothing, got {stdout:?}"
    );

    let store = daemon.open_store();
    let obs = store
        .query_observations(Some(&repo_scope()), None, None, 50)
        .expect("query observations");
    assert_eq!(obs.len(), 1, "exactly one observation should land");
    let o = &obs[0];
    assert_eq!(o.kind, ObservationKind::Command);
    assert_eq!(
        o.content,
        "Tool: Bash\n\n$ cargo build --workspace\n\n{\n  \"exitCode\": 0\n}"
    );
    // repoId is the project root the hook routes on (#343); cwd == REPO_ROOT.
    assert_eq!(o.scope_ids.repo_id.as_deref(), Some(REPO_ROOT));
    assert_eq!(o.scope_ids.session_id.as_deref(), Some(SESSION));
    assert_eq!(o.provenance["toolName"], json!("Bash"));
    assert_eq!(o.provenance["command"], json!("cargo"));
    assert_eq!(o.provenance["exitCode"], json!(0));

    daemon.join().await;
}

/// `kindling hook --agent codex` tags the stored observation and the session
/// capsule with `agentId: "codex"` (CODEX-002, CODEX-003), and the default run
/// in the same project keeps `claude`. The flag reaches the stored row end to
/// end, not only the argument parser.
#[tokio::test]
async fn hook_agent_flag_sets_agent_id_on_stored_rows() {
    let daemon = Daemon::start().await;
    let codex_session = "sess-e2e-codex";

    let start = json!({ "session_id": codex_session, "cwd": REPO_ROOT, "source": "startup" });
    let (ok, _, stderr) = daemon
        .run_hook_args_on(
            &daemon.socket_path,
            &["--agent", "codex", "session-start"],
            &start.to_string(),
        )
        .await;
    assert!(ok, "session-start --agent codex should exit 0:\n{stderr}");

    let codex_tool = json!({
        "session_id": codex_session,
        "cwd": REPO_ROOT,
        "tool_name": "Bash",
        "tool_input": { "command": "cargo build --workspace" },
        "tool_result": { "exitCode": 0 },
    });
    let (ok, _, stderr) = daemon
        .run_hook_args_on(
            &daemon.socket_path,
            &["--agent", "codex", "post-tool-use"],
            &codex_tool.to_string(),
        )
        .await;
    assert!(ok, "post-tool-use --agent codex should exit 0:\n{stderr}");

    let claude_tool = json!({
        "session_id": SESSION,
        "cwd": REPO_ROOT,
        "tool_name": "Bash",
        "tool_input": { "command": "cargo test --workspace" },
        "tool_result": { "exitCode": 0 },
    });
    let (ok, _) = daemon
        .run_hook("post-tool-use", &claude_tool.to_string())
        .await;
    assert!(ok, "default post-tool-use should exit 0");

    let store = daemon.open_store();
    let obs = store
        .query_observations(Some(&repo_scope()), None, None, 50)
        .expect("query observations");
    assert_eq!(obs.len(), 2, "both captures should land: {obs:?}");
    for o in &obs {
        let expected = match o.scope_ids.session_id.as_deref() {
            Some(s) if s == codex_session => "codex",
            Some(SESSION) => "claude",
            _ => panic!("a stored observation has an unexpected session"),
        };
        assert_eq!(o.scope_ids.agent_id.as_deref(), Some(expected));
    }

    let capsule = store
        .get_open_capsule_for_session(codex_session)
        .expect("query open capsule")
        .expect("session-start opened the codex capsule");
    assert_eq!(capsule.scope_ids.agent_id.as_deref(), Some("codex"));

    daemon.join().await;
}

/// User-prompt and subagent-stop capture hooks also land rows.
#[tokio::test]
async fn user_prompt_and_subagent_land_observations() {
    let daemon = Daemon::start().await;

    let (ok, _) = daemon
        .run_hook(
            "user-prompt-submit",
            &json!({ "session_id": SESSION, "cwd": REPO_ROOT, "content": "refactor the parser" })
                .to_string(),
        )
        .await;
    assert!(ok);

    let (ok, _) = daemon
        .run_hook(
            "subagent-stop",
            &json!({
                "session_id": SESSION, "cwd": REPO_ROOT,
                "agent_type": "code-reviewer", "output": "LGTM"
            })
            .to_string(),
        )
        .await;
    assert!(ok);

    let store = daemon.open_store();
    let obs = store
        .query_observations(Some(&repo_scope()), None, None, 50)
        .expect("query observations");
    assert_eq!(obs.len(), 2);
    let kinds: Vec<ObservationKind> = obs.iter().map(|o| o.kind).collect();
    assert!(kinds.contains(&ObservationKind::Message));
    assert!(kinds.contains(&ObservationKind::NodeEnd));

    daemon.join().await;
}

/// A SubagentStop payload in Claude Code's documented shape stores the
/// subagent's final text (`last_assistant_message`) and its `agent_id`.
#[tokio::test]
async fn subagent_stop_stores_last_assistant_message() {
    let daemon = Daemon::start().await;

    let (ok, stdout) = daemon
        .run_hook(
            "subagent-stop",
            &json!({
                "session_id": SESSION, "cwd": REPO_ROOT,
                "hook_event_name": "SubagentStop", "stop_hook_active": false,
                "agent_id": "a1b2c3", "agent_type": "Explore",
                "agent_transcript_path": "/tmp/agent-a1b2c3.jsonl",
                "last_assistant_message": "Found the bug in parser.rs"
            })
            .to_string(),
        )
        .await;
    assert!(ok);
    assert!(
        stdout.is_empty(),
        "subagent-stop prints nothing: {stdout:?}"
    );

    let store = daemon.open_store();
    let obs = store
        .query_observations(Some(&repo_scope()), None, None, 50)
        .expect("query observations");
    assert_eq!(obs.len(), 1);
    assert_eq!(obs[0].kind, ObservationKind::NodeEnd);
    assert_eq!(
        obs[0].content,
        "Subagent: Explore\n\nOutput:\nFound the bug in parser.rs"
    );
    assert_eq!(obs[0].provenance["agentId"], json!("a1b2c3"));

    daemon.join().await;
}

/// A wrong-typed `agent_id` or `last_assistant_message` costs only that
/// field (#340): the subagent result is still stored, and stderr names the
/// ignored field.
#[tokio::test]
async fn subagent_stop_wrong_typed_agent_field_still_captures() {
    // This test asserts stderr exactly. `Daemon::start` opens the project
    // database first, so the hook's 500 ms capsule lookup never races the
    // daemon's first open on a slow machine and logs an extra timeout warning.
    let daemon = Daemon::start().await;

    let cases = [
        (
            json!({
                "session_id": SESSION, "cwd": REPO_ROOT, "agent_type": "Explore",
                "agent_id": 42, "last_assistant_message": "Found the bug"
            }),
            "agent_id",
        ),
        (
            json!({
                "session_id": SESSION, "cwd": REPO_ROOT, "agent_type": "Plan",
                "agent_id": "a9", "last_assistant_message": { "text": "x" },
                "output": "legacy text"
            }),
            "last_assistant_message",
        ),
    ];
    for (payload, field) in &cases {
        let (ok, stdout, stderr) = daemon
            .run_hook_on(&daemon.socket_path, "subagent-stop", &payload.to_string())
            .await;
        assert!(ok, "{field}: subagent-stop should exit 0");
        assert!(stdout.is_empty(), "{field}: stdout {stdout:?}");
        assert_eq!(
            stderr.trim_end(),
            format!(
                "[kindling] SubagentStop warning: ignored field(s) that could not be read: {field}"
            ),
        );
    }

    let store = daemon.open_store();
    let obs = store
        .query_observations(Some(&repo_scope()), None, None, 50)
        .expect("query observations");
    assert_eq!(obs.len(), 2, "both subagent results stored: {obs:?}");
    let find = |content: &str| {
        obs.iter()
            .find(|o| o.content == content)
            .unwrap_or_else(|| panic!("no observation {content:?} in {obs:?}"))
    };
    let explore = find("Subagent: Explore\n\nOutput:\nFound the bug");
    assert_eq!(explore.kind, ObservationKind::NodeEnd);
    assert!(explore.provenance.get("agentId").is_none());
    let plan = find("Subagent: Plan\n\nOutput:\nlegacy text");
    assert_eq!(plan.provenance["agentId"], json!("a9"));

    daemon.join().await;
}

/// (b) session-start emits the injection envelope with the daemon-formatted
/// markdown (after seeding an observation so there is something to inject).
#[tokio::test]
async fn session_start_emits_injection_envelope() {
    let daemon = Daemon::start().await;

    // Seed a prior observation so SessionStart has recent activity to inject.
    let (ok, _) = daemon
        .run_hook(
            "post-tool-use",
            &json!({
                "session_id": "prior", "cwd": REPO_ROOT,
                "tool_name": "Read", "tool_input": { "file_path": "/seed.rs" }
            })
            .to_string(),
        )
        .await;
    assert!(ok);

    let (ok, stdout) = daemon
        .run_hook(
            "session-start",
            &json!({ "session_id": SESSION, "cwd": REPO_ROOT }).to_string(),
        )
        .await;
    assert!(ok, "session-start should exit 0");
    assert!(!stdout.is_empty(), "should emit an envelope");

    let v: Value = serde_json::from_str(&stdout).expect("stdout is JSON");
    assert_eq!(v["continue"], json!(true));
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart");
    let ctx = v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("additionalContext string");
    assert!(
        ctx.contains("Prior Context (from Kindling)"),
        "daemon markdown header present: {ctx:?}"
    );
    assert!(
        ctx.contains("Recent Activity"),
        "recent activity section: {ctx:?}"
    );

    // And the session capsule was opened.
    let store = daemon.open_store();
    let cap = store
        .get_open_capsule_for_session(SESSION)
        .expect("get open capsule")
        .expect("capsule should be open");
    assert_eq!(cap.status, CapsuleStatus::Open);
    assert_eq!(cap.intent, "Claude Code session");
    // Recovery closes only capsules with this intent, so the hook and the
    // daemon's eligibility rule must use the same constant.
    assert_eq!(cap.intent, kindling_types::CLAUDE_CODE_SESSION_INTENT);

    daemon.join().await;
}

/// session-start with an empty project prints nothing (no context to inject)
/// but still opens the capsule and exits 0.
#[tokio::test]
async fn session_start_empty_prints_nothing_but_opens_capsule() {
    let daemon = Daemon::start().await;

    let (ok, stdout) = daemon
        .run_hook(
            "session-start",
            &json!({ "session_id": SESSION, "cwd": REPO_ROOT }).to_string(),
        )
        .await;
    assert!(ok);
    assert!(
        stdout.is_empty(),
        "nothing to inject → empty stdout, got {stdout:?}"
    );

    let store = daemon.open_store();
    assert!(store
        .get_open_capsule_for_session(SESSION)
        .expect("get open capsule")
        .is_some());

    daemon.join().await;
}

/// Capsules in the project DB for `session_id`, in any status.
fn capsules_for(store: &SqliteKindlingStore, session_id: &str) -> Vec<Capsule> {
    store
        .export_capsules(None)
        .expect("export capsules")
        .into_iter()
        .filter(|c| c.scope_ids.session_id.as_deref() == Some(session_id))
        .collect()
}

/// (c) A session's capsule stays open across turns and closes once, on
/// session-end. Claude Code fires `Stop` after every response, so `stop` must
/// not close it.
#[tokio::test]
async fn capsule_stays_open_across_turns_and_closes_on_session_end() {
    let daemon = Daemon::start().await;
    let ctx = |extra: Value| {
        let mut v = json!({ "session_id": SESSION, "cwd": REPO_ROOT });
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        v.to_string()
    };

    let (ok, _) = daemon
        .run_hook("session-start", &ctx(json!({ "source": "startup" })))
        .await;
    assert!(ok);

    for turn in ["first turn", "second turn"] {
        let (ok, _) = daemon
            .run_hook("user-prompt-submit", &ctx(json!({ "prompt": turn })))
            .await;
        assert!(ok);
        let (ok, stdout) = daemon
            .run_hook(
                "stop",
                &ctx(json!({ "stop_hook_active": false, "last_assistant_message": "done" })),
            )
            .await;
        assert!(ok, "stop exits 0");
        assert!(stdout.is_empty());
        assert!(
            daemon
                .open_store()
                .get_open_capsule_for_session(SESSION)
                .expect("get open capsule")
                .is_some(),
            "capsule closed by stop after {turn:?}"
        );
    }

    let (ok, stdout) = daemon
        .run_hook(
            "session-end",
            &ctx(json!({ "hook_event_name": "SessionEnd", "reason": "prompt_input_exit" })),
        )
        .await;
    assert!(ok, "session-end exits 0");
    assert!(stdout.is_empty(), "session-end prints nothing");

    let capsules = capsules_for(&daemon.open_store(), SESSION);
    assert_eq!(capsules.len(), 1, "one capsule per session: {capsules:?}");
    assert_eq!(capsules[0].status, CapsuleStatus::Closed);

    daemon.join().await;
}

/// session-end closes only its own session's capsule, never a concurrent
/// session's in the same project.
#[tokio::test]
async fn session_end_closes_only_its_own_session() {
    let daemon = Daemon::start().await;
    for session in ["sess-a", "sess-b"] {
        let (ok, _) = daemon
            .run_hook(
                "session-start",
                &json!({ "session_id": session, "cwd": REPO_ROOT }).to_string(),
            )
            .await;
        assert!(ok);
    }

    let (ok, _) = daemon
        .run_hook(
            "session-end",
            &json!({ "session_id": "sess-a", "cwd": REPO_ROOT, "reason": "other" }).to_string(),
        )
        .await;
    assert!(ok);

    let store = daemon.open_store();
    assert!(store
        .get_open_capsule_for_session("sess-a")
        .expect("get open capsule")
        .is_none());
    assert!(
        store
            .get_open_capsule_for_session("sess-b")
            .expect("get open capsule")
            .is_some(),
        "the other session's capsule was closed"
    );

    daemon.join().await;
}

/// session-end passes a supplied `summary` through to the close, as stop used
/// to. Claude Code sends none; scripted callers may.
#[tokio::test]
async fn session_end_stores_a_supplied_summary() {
    let daemon = Daemon::start().await;
    let (ok, _) = daemon
        .run_hook(
            "session-start",
            &json!({ "session_id": SESSION, "cwd": REPO_ROOT }).to_string(),
        )
        .await;
    assert!(ok);
    let (ok, _) = daemon
        .run_hook(
            "session-end",
            &json!({ "session_id": SESSION, "cwd": REPO_ROOT, "summary": "did the thing" })
                .to_string(),
        )
        .await;
    assert!(ok);

    let store = daemon.open_store();
    let capsule = &capsules_for(&store, SESSION)[0];
    assert_eq!(capsule.status, CapsuleStatus::Closed);
    let summary = store
        .get_latest_summary_for_capsule(&capsule.id)
        .expect("get summary")
        .expect("summary stored");
    assert_eq!(summary.content, "did the thing");

    daemon.join().await;
}

/// SUMM-002 (#348): Claude Code's SessionEnd payload carries no summary, so
/// session-end asks the service for the digest of the session's observations.
/// It becomes the scope's current summary, and the next resumed session's
/// SessionStart injects it.
#[tokio::test]
async fn session_end_without_summary_stores_a_digest_that_resume_injects() {
    let daemon = Daemon::start().await;
    let ctx = |extra: Value| {
        let mut v = json!({ "session_id": SESSION, "cwd": REPO_ROOT });
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        v.to_string()
    };

    let (ok, _) = daemon
        .run_hook("session-start", &ctx(json!({ "source": "startup" })))
        .await;
    assert!(ok);
    let events = [
        (
            "user-prompt-submit",
            json!({ "prompt": "fix the flaky parser test" }),
        ),
        (
            "post-tool-use",
            json!({
                "tool_name": "Edit", "tool_use_id": "toolu_edit",
                "tool_input": { "file_path": "/repo/src/parser.rs", "old_string": "a", "new_string": "b" }
            }),
        ),
        (
            "post-tool-use",
            json!({
                "tool_name": "Bash", "tool_use_id": "toolu_bash",
                "tool_input": { "command": "cargo test -p parser" },
                "tool_response": { "stdout": "", "stderr": "1 failed", "exitCode": 101 }
            }),
        ),
        (
            "subagent-stop",
            json!({ "agent_type": "Explore", "last_assistant_message": "parser.rs owns the tokenizer" }),
        ),
    ];
    for (hook, extra) in events {
        let (ok, _) = daemon.run_hook(hook, &ctx(extra)).await;
        assert!(ok, "{hook} exits 0");
    }

    // The documented SessionEnd payload: no summary field.
    let (ok, stdout) = daemon
        .run_hook(
            "session-end",
            &ctx(json!({ "hook_event_name": "SessionEnd", "reason": "prompt_input_exit" })),
        )
        .await;
    assert!(ok, "session-end exits 0");
    assert!(stdout.is_empty());

    let store = daemon.open_store();
    let capsule = &capsules_for(&store, SESSION)[0];
    assert_eq!(capsule.status, CapsuleStatus::Closed);
    let summary = store
        .get_latest_summary_for_capsule(&capsule.id)
        .expect("get summary")
        .expect("a digest is stored");
    assert_eq!(summary.confidence, 0.5);
    for needle in [
        "Session digest",
        "Files touched:\n- /repo/src/parser.rs",
        "Failed commands:\n- $ cargo test -p parser (exit 101)",
        "Recent prompts:\n- fix the flaky parser test",
        "Subagent results:\n- Subagent: Explore Output: parser.rs owns the tokenizer",
    ] {
        assert!(
            summary.content.contains(needle),
            "{needle:?} in {}",
            summary.content
        );
    }
    let attached = store
        .get_capsule(&capsule.id)
        .expect("get capsule")
        .expect("capsule")
        .observation_ids;
    assert_eq!(summary.evidence_refs.len(), 4, "{summary:?}");
    assert!(
        summary.evidence_refs.iter().all(|id| attached.contains(id)),
        "evidence refs {:?} are the capsule's observations {attached:?}",
        summary.evidence_refs
    );

    // The next session in the project resumes and gets the digest injected.
    let (ok, stdout) = daemon
        .run_hook(
            "session-start",
            &json!({ "session_id": "next", "cwd": REPO_ROOT, "source": "resume" }).to_string(),
        )
        .await;
    assert!(ok);
    let v: Value = serde_json::from_str(&stdout).expect("stdout is JSON");
    let injected = v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("additionalContext string");
    assert!(
        injected.contains("## Session Summary\nSession digest"),
        "digest injected: {injected}"
    );
    assert!(
        injected.contains("cargo test -p parser (exit 101)"),
        "{injected}"
    );

    daemon.join().await;
}

/// A repeated SessionStart for a session whose capsule is still open (compact,
/// resume) reuses it. After session-end, a resumed session gets a new capsule:
/// a capsule never reopens.
#[tokio::test]
async fn repeated_session_start_reuses_the_open_capsule() {
    let daemon = Daemon::start().await;
    for source in ["startup", "compact", "resume"] {
        let (ok, _) = daemon
            .run_hook(
                "session-start",
                &json!({ "session_id": SESSION, "cwd": REPO_ROOT, "source": source }).to_string(),
            )
            .await;
        assert!(ok, "session-start ({source}) exits 0");
    }
    assert_eq!(capsules_for(&daemon.open_store(), SESSION).len(), 1);

    let (ok, _) = daemon
        .run_hook(
            "session-end",
            &json!({ "session_id": SESSION, "cwd": REPO_ROOT, "reason": "resume" }).to_string(),
        )
        .await;
    assert!(ok);
    let (ok, _) = daemon
        .run_hook(
            "session-start",
            &json!({ "session_id": SESSION, "cwd": REPO_ROOT, "source": "resume" }).to_string(),
        )
        .await;
    assert!(ok);

    let capsules = capsules_for(&daemon.open_store(), SESSION);
    let open = capsules
        .iter()
        .filter(|c| c.status == CapsuleStatus::Open)
        .count();
    assert_eq!(
        (capsules.len(), open),
        (2, 1),
        "one closed and one open capsule: {capsules:?}"
    );

    daemon.join().await;
}

/// session-end with no open capsule is a no-op success.
#[tokio::test]
async fn session_end_without_open_capsule_is_ok() {
    let daemon = Daemon::start().await;
    let (ok, stdout) = daemon
        .run_hook(
            "session-end",
            &json!({ "session_id": "ghost", "cwd": REPO_ROOT, "reason": "other" }).to_string(),
        )
        .await;
    assert!(ok, "session-end with no capsule still exits 0");
    assert!(stdout.is_empty());
    daemon.join().await;
}

/// Run `kindling hook <hook_type>` with no daemon running: `KINDLING_SOCK`
/// points at `socket_path` and `KINDLING_BIN` is a stub that records any
/// attempt to start the daemon in `marker`. Returns (exit_ok, stderr).
#[cfg(unix)]
async fn run_hook_without_daemon(
    home: &Path,
    socket_path: &Path,
    marker: &Path,
    hook_type: &str,
    stdin_json: &str,
) -> (bool, String) {
    use std::os::unix::fs::PermissionsExt;
    let stub = home.join("fake-kindling");
    std::fs::write(&stub, "#!/bin/sh\ntouch \"$KINDLING_SPAWN_MARKER\"\n").unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();

    let child = Command::new(env!("CARGO_BIN_EXE_kindling"))
        .arg("hook")
        .arg(hook_type)
        .env("HOME", home)
        .env("KINDLING_SOCK", socket_path)
        .env("KINDLING_REPO_ROOT", REPO_ROOT)
        .env("KINDLING_BIN", &stub)
        .env("KINDLING_SPAWN_MARKER", marker)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn kindling hook");
    let output = output_within(child, stdin_json.as_bytes(), HOOK_TIMEOUT)
        .await
        .expect("hook timed out");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// SessionEnd has a short time budget (about 1.5 s), so session-end never
/// starts a daemon: with none running it logs, exits 0 and leaves the capsule
/// open. Covers a missing socket and a stale socket path left by a crash.
#[cfg(unix)]
#[tokio::test]
async fn session_end_does_not_start_the_daemon() {
    let home = tempfile::tempdir().unwrap();
    let payload = json!({ "session_id": SESSION, "cwd": REPO_ROOT, "reason": "other" }).to_string();

    // Control: other hooks do start the daemon, so the stub is wired up.
    let marker = home.path().join("spawned-by-start");
    let socket = home.path().join("missing.sock");
    let (ok, _) =
        run_hook_without_daemon(home.path(), &socket, &marker, "session-start", &payload).await;
    assert!(ok);
    assert!(
        marker.exists(),
        "session-start should try to start the daemon"
    );

    let stale = home.path().join("stale.sock");
    std::fs::write(&stale, b"").unwrap();
    for socket in [home.path().join("missing.sock"), stale] {
        let marker = home.path().join("spawned-by-end");
        let (ok, stderr) =
            run_hook_without_daemon(home.path(), &socket, &marker, "session-end", &payload).await;
        assert!(ok, "session-end exits 0 without a daemon");
        assert!(
            !marker.exists(),
            "session-end must not start the daemon ({})",
            socket.display()
        );
        assert!(stderr.contains("SessionEnd"), "logged: {stderr:?}");
    }
}

/// A payload without a session id has no key to find a capsule by later, so
/// session-start opens none. Context is still injected.
#[tokio::test]
async fn session_start_without_session_id_opens_no_capsule() {
    let daemon = Daemon::start().await;

    // Seed a prior observation so there is context to inject.
    let (ok, _) = daemon
        .run_hook(
            "post-tool-use",
            &json!({
                "session_id": "prior", "cwd": REPO_ROOT,
                "tool_name": "Read", "tool_input": { "file_path": "/seed.rs" }
            })
            .to_string(),
        )
        .await;
    assert!(ok);

    for payload in [
        json!({ "cwd": REPO_ROOT, "source": "startup" }),
        json!({ "session_id": "", "cwd": REPO_ROOT, "source": "startup" }),
    ] {
        let (ok, stdout) = daemon.run_hook("session-start", &payload.to_string()).await;
        assert!(ok, "session-start exits 0 for {payload}");
        let v: Value = serde_json::from_str(&stdout).expect("envelope is still emitted");
        assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart");
    }

    let store = daemon.open_store();
    let capsules = store.export_capsules(None).expect("export capsules");
    assert!(
        capsules.is_empty(),
        "no capsule may be opened without a session id, got {capsules:?}"
    );

    daemon.join().await;
}

/// Start then end without a session id leaves no capsule open (the start used
/// to open `session-<ms>` while the end looked up `unknown`).
#[tokio::test]
async fn start_and_end_without_session_id_leave_no_open_capsule() {
    let daemon = Daemon::start().await;

    let (ok, _) = daemon
        .run_hook(
            "session-start",
            &json!({ "cwd": REPO_ROOT, "source": "startup" }).to_string(),
        )
        .await;
    assert!(ok);
    let (ok, _) = daemon
        .run_hook("session-end", &json!({ "cwd": REPO_ROOT }).to_string())
        .await;
    assert!(ok);

    let store = daemon.open_store();
    let open: Vec<_> = store
        .export_capsules(None)
        .expect("export capsules")
        .into_iter()
        .filter(|c| c.status == CapsuleStatus::Open)
        .collect();
    assert!(open.is_empty(), "orphaned open capsule: {open:?}");

    daemon.join().await;
}

/// A session-end without a session id must not close a capsule that belongs to
/// a real session, even one whose id happens to be the old `unknown` fallback.
#[tokio::test]
async fn session_end_without_session_id_closes_no_capsule() {
    let daemon = Daemon::start().await;

    let (ok, _) = daemon
        .run_hook(
            "session-start",
            &json!({ "session_id": "unknown", "cwd": REPO_ROOT }).to_string(),
        )
        .await;
    assert!(ok);
    let (ok, stdout) = daemon
        .run_hook("session-end", &json!({ "cwd": REPO_ROOT }).to_string())
        .await;
    assert!(ok, "session-end without a session id exits 0");
    assert!(stdout.is_empty());

    let store = daemon.open_store();
    assert!(
        store
            .get_open_capsule_for_session("unknown")
            .expect("get open capsule")
            .is_some(),
        "another session's capsule was closed"
    );

    daemon.join().await;
}

/// Run `hook_type` for `session_id` with `extra` merged into the payload.
async fn run_for(daemon: &Daemon, hook_type: &str, session_id: &str, extra: Value) {
    let mut payload = json!({ "session_id": session_id, "cwd": REPO_ROOT });
    payload
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let (ok, stdout) = daemon.run_hook(hook_type, &payload.to_string()).await;
    assert!(ok, "{hook_type} exits 0");
    assert!(stdout.is_empty() || hook_type == "session-start");
}

/// One payload for each capture hook.
fn capture_events() -> [(&'static str, Value); 4] {
    [
        (
            "post-tool-use",
            json!({ "tool_name": "Read", "tool_input": { "file_path": "/a.rs" } }),
        ),
        (
            "post-tool-use-failure",
            json!({ "tool_name": "Bash", "tool_input": { "command": "false" }, "error": "exit 1" }),
        ),
        ("user-prompt-submit", json!({ "prompt": "fix the parser" })),
        (
            "subagent-stop",
            json!({ "agent_type": "code-reviewer", "output": "LGTM" }),
        ),
    ]
}

/// Ids of the observations stored for `session_id`, sorted.
fn observation_ids_for(store: &SqliteKindlingStore, session_id: &str) -> Vec<String> {
    let scope = ScopeIds {
        session_id: Some(session_id.to_string()),
        ..Default::default()
    };
    let mut ids: Vec<String> = store
        .query_observations(Some(&scope), None, None, 50)
        .expect("query observations")
        .into_iter()
        .map(|o| o.id)
        .collect();
    ids.sort();
    ids
}

/// A capsule's attached observation ids, sorted.
fn attached(capsule: &Capsule) -> Vec<String> {
    let mut ids = capsule.observation_ids.clone();
    ids.sort();
    ids
}

/// Every capture hook attaches its observation to the session's open capsule,
/// across turns.
#[tokio::test]
async fn capture_hooks_attach_to_the_session_capsule() {
    retry_on_hook_budget(
        "capture_hooks_attach_to_the_session_capsule",
        capture_hooks_attach_scenario,
    )
    .await;
}

/// One attempt of [`capture_hooks_attach_to_the_session_capsule`].
async fn capture_hooks_attach_scenario() {
    let daemon = Daemon::start().await;
    run_for(
        &daemon,
        "session-start",
        SESSION,
        json!({ "source": "startup" }),
    )
    .await;
    for (hook_type, extra) in capture_events() {
        run_for(&daemon, hook_type, SESSION, extra).await;
        run_for(&daemon, "stop", SESSION, json!({})).await;
    }
    run_for(
        &daemon,
        "session-end",
        SESSION,
        json!({ "reason": "other" }),
    )
    .await;

    let store = daemon.open_store();
    let observations = observation_ids_for(&store, SESSION);
    assert_eq!(observations.len(), 4, "one observation per capture hook");
    let capsules = capsules_for(&store, SESSION);
    assert_eq!(capsules.len(), 1);
    assert_eq!(capsules[0].status, CapsuleStatus::Closed);
    assert_eq!(
        attached(&capsules[0]),
        observations,
        "every observation is attached"
    );

    daemon.join().await;
}

/// With no open capsule for the session (it never started under this
/// version, or its capsule was already closed), capture still stores the
/// observation, unattached, and opens no capsule.
#[tokio::test]
async fn capture_without_an_open_capsule_appends_unattached() {
    let daemon = Daemon::start().await;

    // Never started.
    run_for(
        &daemon,
        "post-tool-use",
        "never-started",
        capture_events()[0].1.clone(),
    )
    .await;
    // Already ended: a late event must not reopen or attach to anything.
    run_for(&daemon, "session-start", SESSION, json!({})).await;
    run_for(
        &daemon,
        "session-end",
        SESSION,
        json!({ "reason": "other" }),
    )
    .await;
    run_for(
        &daemon,
        "user-prompt-submit",
        SESSION,
        json!({ "prompt": "late" }),
    )
    .await;

    let store = daemon.open_store();
    assert_eq!(observation_ids_for(&store, "never-started").len(), 1);
    assert!(capsules_for(&store, "never-started").is_empty());
    assert_eq!(observation_ids_for(&store, SESSION).len(), 1);
    let capsules = capsules_for(&store, SESSION);
    assert_eq!(capsules.len(), 1, "no capsule opened for the late event");
    assert!(capsules[0].observation_ids.is_empty());

    daemon.join().await;
}

/// Observations attach only to their own session's capsule when sessions
/// overlap in one project.
#[tokio::test]
async fn capture_attaches_only_to_its_own_session() {
    let daemon = Daemon::start().await;
    for session in ["sess-a", "sess-b"] {
        run_for(&daemon, "session-start", session, json!({})).await;
    }
    run_for(
        &daemon,
        "user-prompt-submit",
        "sess-a",
        json!({ "prompt": "a" }),
    )
    .await;
    run_for(
        &daemon,
        "user-prompt-submit",
        "sess-b",
        json!({ "prompt": "b" }),
    )
    .await;

    let store = daemon.open_store();
    for session in ["sess-a", "sess-b"] {
        assert_eq!(
            attached(&capsules_for(&store, session)[0]),
            observation_ids_for(&store, session),
            "each capsule holds only its own session's observations"
        );
    }

    daemon.join().await;
}

/// A capture without a session id is stored under the `unknown` placeholder
/// but never attached to a capsule, not even a real session named `unknown`.
#[tokio::test]
async fn capture_without_session_id_attaches_to_no_capsule() {
    let daemon = Daemon::start().await;
    run_for(&daemon, "session-start", "unknown", json!({})).await;

    let (ok, _) = daemon
        .run_hook(
            "user-prompt-submit",
            &json!({ "cwd": REPO_ROOT, "prompt": "no session id" }).to_string(),
        )
        .await;
    assert!(ok);

    let store = daemon.open_store();
    assert_eq!(observation_ids_for(&store, "unknown").len(), 1);
    assert!(capsules_for(&store, "unknown")[0]
        .observation_ids
        .is_empty());

    daemon.join().await;
}

/// The capsule lookup uses the trimmed session key: a blank or wrong-typed
/// `session_id` attaches to no capsule (not even a real session named
/// `unknown`), and a padded one attaches to its own session's capsule.
#[tokio::test]
async fn capture_attaches_by_the_trimmed_session_key_only() {
    let daemon = Daemon::start().await;
    run_for(&daemon, "session-start", "unknown", json!({})).await;
    run_for(&daemon, "session-start", "sess-p", json!({})).await;

    for session_id in [json!("   "), json!(""), json!(42), json!(null)] {
        let payload = json!({ "session_id": session_id, "cwd": REPO_ROOT, "prompt": "no key" });
        let (ok, _) = daemon
            .run_hook("user-prompt-submit", &payload.to_string())
            .await;
        assert!(ok, "user-prompt-submit exits 0");
    }
    let payload = json!({ "session_id": "  sess-p  ", "cwd": REPO_ROOT, "prompt": "padded" });
    let (ok, _) = daemon
        .run_hook("user-prompt-submit", &payload.to_string())
        .await;
    assert!(ok, "user-prompt-submit exits 0");

    let store = daemon.open_store();
    assert!(
        capsules_for(&store, "unknown")[0]
            .observation_ids
            .is_empty(),
        "an observation without a usable session key attached to a capsule"
    );
    let padded = capsules_for(&store, "sess-p");
    assert_eq!(padded.len(), 1);
    assert_eq!(
        padded[0].observation_ids.len(),
        1,
        "the padded id attaches to its trimmed session's capsule"
    );

    daemon.join().await;
}

/// After session-end, a resumed session gets a new capsule: later
/// observations attach to it, and the closed capsule keeps only what was
/// captured while it was open.
#[tokio::test]
async fn capture_after_resume_attaches_to_the_new_capsule_not_the_closed_one() {
    let daemon = Daemon::start().await;
    run_for(
        &daemon,
        "session-start",
        SESSION,
        json!({ "source": "startup" }),
    )
    .await;
    run_for(
        &daemon,
        "user-prompt-submit",
        SESSION,
        json!({ "prompt": "first" }),
    )
    .await;
    run_for(
        &daemon,
        "session-end",
        SESSION,
        json!({ "reason": "resume" }),
    )
    .await;
    run_for(
        &daemon,
        "user-prompt-submit",
        SESSION,
        json!({ "prompt": "between" }),
    )
    .await;
    run_for(
        &daemon,
        "session-start",
        SESSION,
        json!({ "source": "resume" }),
    )
    .await;
    run_for(
        &daemon,
        "user-prompt-submit",
        SESSION,
        json!({ "prompt": "second" }),
    )
    .await;

    let store = daemon.open_store();
    assert_eq!(observation_ids_for(&store, SESSION).len(), 3);
    let capsules = capsules_for(&store, SESSION);
    assert_eq!(
        capsules.len(),
        2,
        "resume after session-end opens a new capsule"
    );
    let (closed, open): (Vec<_>, Vec<_>) = capsules
        .iter()
        .partition(|c| c.status == CapsuleStatus::Closed);
    assert_eq!(closed.len(), 1);
    assert_eq!(open.len(), 1);
    assert_eq!(
        closed[0].observation_ids.len(),
        1,
        "nothing attaches to the capsule after it closes"
    );
    assert_eq!(
        open[0].observation_ids.len(),
        1,
        "the resumed session's observation attaches to the new capsule"
    );

    daemon.join().await;
}

/// A proxy socket in front of the daemon that answers
/// `GET /v1/capsules/open` with a 500 and forwards every other request. The
/// client opens one connection per request, so the request line of each
/// connection decides.
#[cfg(unix)]
async fn start_capsule_lookup_failing_proxy(dir: &Path, upstream: PathBuf) -> PathBuf {
    start_capsule_lookup_proxy(dir, upstream, LookupFault::Error).await
}

/// How [`start_capsule_lookup_proxy`] breaks `GET /v1/capsules/open`.
#[cfg(unix)]
#[derive(Clone, Copy)]
enum LookupFault {
    /// Answer with a 500.
    Error,
    /// Hold the connection and never answer.
    Stall,
    /// Answer the lookup normally, but hold `GET /v1/health` open and never
    /// answer it.
    StallHealth,
}

/// A proxy socket in front of the daemon that breaks `GET /v1/capsules/open`
/// as `fault` says and forwards every other request.
#[cfg(unix)]
async fn start_capsule_lookup_proxy(dir: &Path, upstream: PathBuf, fault: LookupFault) -> PathBuf {
    start_capsule_lookup_proxy_timed(dir, upstream, fault, std::sync::Arc::default()).await
}

/// [`start_capsule_lookup_proxy`] that also records in `lookup_at` when the
/// first `GET /v1/capsules/open` request head reached the proxy.
#[cfg(unix)]
async fn start_capsule_lookup_proxy_timed(
    dir: &Path,
    upstream: PathBuf,
    fault: LookupFault,
    lookup_at: std::sync::Arc<std::sync::OnceLock<Instant>>,
) -> PathBuf {
    use tokio::io::AsyncReadExt;
    use tokio::net::{UnixListener, UnixStream};

    let proxy_path = dir.join("proxy.sock");
    let listener = UnixListener::bind(&proxy_path).expect("bind proxy socket");
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let upstream = upstream.clone();
            let lookup_at = std::sync::Arc::clone(&lookup_at);
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buf = [0u8; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match client.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                if head.starts_with(b"GET /v1/capsules/open") {
                    let _ = lookup_at.set(Instant::now());
                }
                if matches!(fault, LookupFault::StallHealth) && head.starts_with(b"GET /v1/health")
                {
                    std::future::pending::<()>().await;
                }
                if !matches!(fault, LookupFault::StallHealth)
                    && head.starts_with(b"GET /v1/capsules/open")
                {
                    if let LookupFault::Stall = fault {
                        // Hold the connection open without ever answering.
                        std::future::pending::<()>().await;
                    }
                    let body = r#"{"error":"injected lookup failure"}"#;
                    let response = format!(
                        "HTTP/1.1 500 Internal Server Error\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = client.write_all(response.as_bytes()).await;
                    return;
                }
                let Ok(mut server) = UnixStream::connect(&upstream).await else {
                    return;
                };
                if server.write_all(&head).await.is_ok() {
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                }
            });
        }
    });
    proxy_path
}

/// When the capsule lookup fails, the hook logs a warning and still stores the
/// observation, unattached.
#[cfg(unix)]
#[tokio::test]
async fn capture_stores_the_observation_when_the_capsule_lookup_fails() {
    let daemon = Daemon::start().await;
    run_for(&daemon, "session-start", SESSION, json!({})).await;

    let dir = tempfile::tempdir().unwrap();
    let proxy = start_capsule_lookup_failing_proxy(dir.path(), daemon.socket_path.clone()).await;
    let payload = json!({ "session_id": SESSION, "cwd": REPO_ROOT, "prompt": "still stored" });
    let (ok, _stdout, stderr) = daemon
        .run_hook_on(&proxy, "user-prompt-submit", &payload.to_string())
        .await;
    assert!(ok, "hook exits 0");
    assert!(
        stderr.contains("UserPromptSubmit warning: looking up the session capsule"),
        "warning logged: {stderr:?}"
    );

    let store = daemon.open_store();
    assert_eq!(
        observation_ids_for(&store, SESSION).len(),
        1,
        "observation stored"
    );
    let capsules = capsules_for(&store, SESSION);
    assert_eq!(capsules[0].status, CapsuleStatus::Open);
    assert!(capsules[0].observation_ids.is_empty(), "stored unattached");

    daemon.join().await;
}

/// A capsule lookup that never answers is abandoned after the lookup cap
/// (#341's hook budget): the hook logs it, still stores the observation
/// unattached, and does not spend a full request timeout on the lookup.
#[cfg(unix)]
#[tokio::test]
async fn capture_abandons_a_stalled_capsule_lookup_and_still_stores() {
    let daemon = Daemon::start().await;
    run_for(&daemon, "session-start", SESSION, json!({})).await;

    let dir = tempfile::tempdir().unwrap();
    let lookup_at = std::sync::Arc::new(std::sync::OnceLock::new());
    let proxy = start_capsule_lookup_proxy_timed(
        dir.path(),
        daemon.socket_path.clone(),
        LookupFault::Stall,
        std::sync::Arc::clone(&lookup_at),
    )
    .await;
    let payload = json!({ "session_id": SESSION, "cwd": REPO_ROOT, "prompt": "still stored" });
    let (ok, _stdout, stderr) = daemon
        .run_hook_on(&proxy, "user-prompt-submit", &payload.to_string())
        .await;
    let exited_at = Instant::now();
    assert!(ok, "hook exits 0");
    assert!(
        stderr.contains("looking up the session capsule: timed out after 500ms"),
        "lookup timeout logged: {stderr:?}"
    );
    // Time from the stalled lookup reaching the proxy to the hook's exit, so
    // process start-up, which CPU starvation can stretch past seconds, is not
    // counted (#676). The lookup cap is 0.5 s; without it the lookup would run
    // to the capture hook's 2 s request timeout.
    let lookup_at = *lookup_at.get().expect("the hook sent the capsule lookup");
    let stalled_for = exited_at - lookup_at;
    assert!(
        stalled_for < Duration::from_millis(1500),
        "lookup not capped: the hook exited {stalled_for:?} after its lookup reached the proxy"
    );

    let store = daemon.open_store();
    assert_eq!(
        observation_ids_for(&store, SESSION).len(),
        1,
        "observation stored"
    );
    assert!(
        capsules_for(&store, SESSION)[0].observation_ids.is_empty(),
        "stored unattached"
    );

    daemon.join().await;
}

/// A blank session id has no key: start opens no capsule and session-end
/// closes nothing. A padded id keys the capsule by its trimmed form, so its
/// start and end open and close the same capsule (the daemon trims the open-capsule
/// lookup) and leave other sessions alone.
#[tokio::test]
async fn blank_and_padded_session_ids_never_orphan_a_capsule() {
    let daemon = Daemon::start().await;
    let run = |hook_type: &'static str, id: &'static str| {
        let payload = json!({ "session_id": id, "cwd": REPO_ROOT }).to_string();
        let daemon = &daemon;
        async move {
            let (ok, _) = daemon.run_hook(hook_type, &payload).await;
            assert!(ok, "{hook_type} exits 0");
        }
    };

    run("session-start", "other").await;
    for blank in ["   ", "\t\n"] {
        run("session-start", blank).await;
        run("session-end", blank).await;
    }
    run("session-start", " pad ").await;
    run("session-end", " pad ").await;

    let store = daemon.open_store();
    let capsules = store.export_capsules(None).expect("export capsules");
    let keys: Vec<(&str, CapsuleStatus)> = capsules
        .iter()
        .map(|c| (c.scope_ids.session_id.as_deref().unwrap_or(""), c.status))
        .collect();
    assert_eq!(
        keys,
        [
            ("other", CapsuleStatus::Open),
            ("pad", CapsuleStatus::Closed)
        ],
        "one capsule per real session, keyed by the trimmed id"
    );

    daemon.join().await;
}

/// A wrong-typed `session_id` (here a number) is dropped to absent by the
/// lenient parse, so it has no capsule key either: session-start opens no
/// capsule but still injects context, and session-end closes nothing, not even the
/// capsule of a real session named after the `unknown` capture placeholder.
#[tokio::test]
async fn wrong_typed_session_id_opens_and_closes_no_capsule() {
    let daemon = Daemon::start().await;

    // A real session whose id equals the capture placeholder, and a prior
    // observation so there is context to inject.
    let (ok, _) = daemon
        .run_hook(
            "session-start",
            &json!({ "session_id": "unknown", "cwd": REPO_ROOT }).to_string(),
        )
        .await;
    assert!(ok);
    let (ok, _) = daemon
        .run_hook(
            "post-tool-use",
            &json!({
                "session_id": "prior", "cwd": REPO_ROOT,
                "tool_name": "Read", "tool_input": { "file_path": "/seed.rs" }
            })
            .to_string(),
        )
        .await;
    assert!(ok);

    let (ok, stdout) = daemon
        .run_hook(
            "session-start",
            &json!({ "session_id": 42, "cwd": REPO_ROOT, "source": "startup" }).to_string(),
        )
        .await;
    assert!(ok, "session-start exits 0 with a wrong-typed session id");
    let v: Value = serde_json::from_str(&stdout).expect("envelope is still emitted");
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart");

    let (ok, stdout) = daemon
        .run_hook(
            "session-end",
            &json!({ "session_id": 42, "cwd": REPO_ROOT, "reason": "other" }).to_string(),
        )
        .await;
    assert!(ok, "session-end exits 0 with a wrong-typed session id");
    assert!(stdout.is_empty());

    let store = daemon.open_store();
    let keys: Vec<(String, CapsuleStatus)> = store
        .export_capsules(None)
        .expect("export capsules")
        .into_iter()
        .map(|c| (c.scope_ids.session_id.unwrap_or_default(), c.status))
        .collect();
    assert_eq!(
        keys,
        [("unknown".to_string(), CapsuleStatus::Open)],
        "a wrong-typed session id must open no capsule and close none"
    );

    daemon.join().await;
}

/// The exact PreCompact stdout: plain-text instructions for Claude Code's
/// compaction summary. Kept in sync with the hook by hand on purpose, so a
/// change to the wording shows up in review.
const PRE_COMPACT_INSTRUCTIONS: &str = "Kindling memory: in the summary, keep the \
current task, its progress and next steps, and any decisions or constraints the user \
stated. You need not restate Kindling's pinned items or session summary: Kindling \
adds them back to the context after compaction.";

/// Claude Code caps a PreCompact hook's stdout at 10,000 characters.
const PRE_COMPACT_STDOUT_LIMIT: usize = 10_000;

/// pre-compact prints plain-text summary instructions, never the JSON context
/// envelope (Claude Code uses PreCompact stdout as instructions for the
/// compaction summary and has no `additionalContext` for this event). The
/// output is identical whether or not the project has stored context.
#[tokio::test]
async fn pre_compact_prints_plain_text_instructions() {
    let daemon = Daemon::start().await;
    let input = json!({
        "session_id": SESSION, "cwd": REPO_ROOT,
        "trigger": "manual", "custom_instructions": null
    })
    .to_string();

    let (ok, empty_project) = daemon.run_hook("pre-compact", &input).await;
    assert!(ok, "pre-compact should exit 0");

    seed_compaction_context(&daemon).await;
    let (ok, seeded_project) = daemon.run_hook("pre-compact", &input).await;
    assert!(ok, "pre-compact should exit 0");

    for stdout in [&empty_project, &seeded_project] {
        assert_eq!(stdout, PRE_COMPACT_INSTRUCTIONS);
        assert!(
            serde_json::from_str::<Value>(stdout).is_err(),
            "stdout must be plain text, not JSON: {stdout:?}"
        );
        assert!(!stdout.contains("additionalContext"));
        assert!(
            stdout.chars().count() < PRE_COMPACT_STDOUT_LIMIT,
            "stdout must stay under the PreCompact cap"
        );
        // No recalled content is embedded in the instructions.
        assert!(!stdout.contains(SEEDED_SUMMARY));
        assert!(!stdout.contains(SEEDED_CONTENT));
    }

    daemon.join().await;
}

const SEEDED_SUMMARY: &str = "Refactored the parser error path";
const SEEDED_CONTENT: &str = "cargo test --workspace passes";
/// 2023-11-14 22:13:20 UTC. The daemon renders it in its own local zone, and
/// the daemon runs in the test process, so [`startup_context`] formats it the
/// same way rather than assuming UTC (#375).
const SEEDED_TS: i64 = 1_700_000_000_000;

/// Seed the project with what the compaction context is built from: a closed
/// session capsule with a summary (through the session-start and session-end
/// hooks), one observation at a fixed timestamp, and a pin on it.
async fn seed_compaction_context(daemon: &Daemon) {
    let (ok, _) = daemon
        .run_hook(
            "session-start",
            &json!({ "session_id": "prior", "cwd": REPO_ROOT, "source": "startup" }).to_string(),
        )
        .await;
    assert!(ok);
    let (ok, _) = daemon
        .run_hook(
            "session-end",
            &json!({ "session_id": "prior", "cwd": REPO_ROOT, "summary": SEEDED_SUMMARY })
                .to_string(),
        )
        .await;
    assert!(ok);

    let store = daemon.open_store();
    store
        .insert_observation(&Observation {
            id: "obs-seeded".to_string(),
            kind: ObservationKind::Command,
            content: SEEDED_CONTENT.to_string(),
            provenance: serde_json::Map::new(),
            ts: SEEDED_TS,
            scope_ids: ScopeIds {
                session_id: Some("prior".to_string()),
                repo_id: Some(REPO_ROOT.to_string()),
                ..Default::default()
            },
            redacted: false,
        })
        .expect("insert observation");
    store
        .insert_pin(&Pin {
            id: "pin-seeded".to_string(),
            target_type: PinTargetType::Observation,
            target_id: "obs-seeded".to_string(),
            reason: Some("keep this".to_string()),
            created_at: SEEDED_TS,
            expires_at: None,
            scope_ids: repo_scope(),
        })
        .expect("insert pin");
}

/// Run session-start with `source` and return its `additionalContext`.
async fn session_start_context(daemon: &Daemon, source: &str) -> String {
    let (ok, stdout) = daemon
        .run_hook(
            "session-start",
            &json!({ "session_id": SESSION, "cwd": REPO_ROOT, "source": source }).to_string(),
        )
        .await;
    assert!(ok, "session-start ({source}) should exit 0");
    let v: Value = serde_json::from_str(&stdout).expect("stdout is JSON");
    assert_eq!(v["continue"], json!(true));
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart");
    v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("additionalContext string")
        .to_string()
}

/// The daemon's SessionStart block for the seeded project. The timestamp is
/// formatted with the daemon's own formatter and offset, because the in-process
/// daemon uses the host's zone, not the hook child's `TZ=UTC`.
fn startup_context() -> String {
    let date = kindling_server::inject::format_local_datetime(
        SEEDED_TS,
        kindling_server::inject::local_offset_seconds(SEEDED_TS),
    );
    format!(
        "# Prior Context (from Kindling)\n\n\
The following is prior session context for this project:\n\
## Pinned Items\n\
- **keep this**: cargo test --workspace passes\n\
## Recent Activity\n\
- [{date}] command: cargo test --workspace passes"
    )
}

/// The summary section the daemon appends to the SessionStart block after
/// compaction or on resume (`source` `compact` or `resume`).
const SUMMARY_SECTION: &str = "\n## Session Summary\nRefactored the parser error path";

/// session-start with `source: startup` injects the normal block: pins and
/// recent activity, no session summary.
#[tokio::test]
async fn session_start_startup_injects_recent_context_only() {
    let daemon = Daemon::start().await;
    seed_compaction_context(&daemon).await;

    let ctx = session_start_context(&daemon, "startup").await;
    assert_eq!(ctx, startup_context());

    daemon.join().await;
}

/// session-start after compaction (`source: compact`) and on resume
/// (`source: resume`) injects one block: the normal block, with each pin
/// listed once, followed by the latest session summary.
#[tokio::test]
async fn session_start_compact_and_resume_add_latest_summary() {
    let daemon = Daemon::start().await;
    seed_compaction_context(&daemon).await;

    for source in ["compact", "resume"] {
        let ctx = session_start_context(&daemon, source).await;
        assert_eq!(
            ctx,
            format!("{}{SUMMARY_SECTION}", startup_context()),
            "source {source}"
        );
        assert_eq!(ctx.matches("- **keep this**").count(), 1, "{source}");
    }

    daemon.join().await;
}

/// `clear`, `fork`, an unknown value and a missing `source` behave like
/// `startup`.
#[tokio::test]
async fn session_start_other_sources_match_startup() {
    let daemon = Daemon::start().await;
    seed_compaction_context(&daemon).await;

    for source in ["clear", "fork", "something-new"] {
        assert_eq!(
            session_start_context(&daemon, source).await,
            startup_context(),
            "source {source}"
        );
    }
    let (ok, stdout) = daemon
        .run_hook(
            "session-start",
            &json!({ "session_id": SESSION, "cwd": REPO_ROOT }).to_string(),
        )
        .await;
    assert!(ok);
    let v: Value = serde_json::from_str(&stdout).expect("stdout is JSON");
    assert_eq!(
        v["hookSpecificOutput"]["additionalContext"],
        startup_context()
    );

    daemon.join().await;
}

/// A wrong-typed `source` costs only that field (#340): SessionStart still
/// injects the startup block, and stderr names `source`.
#[tokio::test]
async fn session_start_wrong_typed_source_still_injects() {
    let daemon = Daemon::start().await;
    seed_compaction_context(&daemon).await;

    for bad in [json!(123), json!({ "kind": "compact" }), json!(["resume"])] {
        let (ok, stdout, stderr) = daemon
            .run_hook_on(
                &daemon.socket_path,
                "session-start",
                &json!({ "session_id": SESSION, "cwd": REPO_ROOT, "source": bad }).to_string(),
            )
            .await;
        assert!(ok, "source {bad}: session-start should exit 0");
        let v: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
            panic!("source {bad}: no injection ({e}); stdout {stdout:?}, stderr {stderr:?}")
        });
        assert_eq!(
            v["hookSpecificOutput"]["additionalContext"],
            startup_context(),
            "source {bad}"
        );
        assert_eq!(
            stderr.trim_end(),
            "[kindling] SessionStart warning: ignored field(s) that could not be read: source",
            "source {bad}"
        );
    }

    daemon.join().await;
}

/// A Unix-socket proxy in front of the daemon that answers every request for
/// `fail_path` with `500` and forwards everything else unchanged. The client
/// opens one connection per request, so the first request line decides.
#[cfg(unix)]
fn start_fault_proxy(daemon_socket: PathBuf, fail_path: &'static str) -> (TempDir, PathBuf) {
    use tokio::io::AsyncReadExt;
    use tokio::net::{UnixListener, UnixStream};

    let dir = tempfile::tempdir().unwrap();
    let proxy_socket = dir.path().join("proxy.sock");
    let listener = UnixListener::bind(&proxy_socket).expect("bind proxy socket");
    tokio::spawn(async move {
        loop {
            let Ok((mut client, _)) = listener.accept().await else {
                return;
            };
            let daemon_socket = daemon_socket.clone();
            tokio::spawn(async move {
                // Read until the request line is complete.
                let mut head = Vec::new();
                let mut chunk = [0u8; 4096];
                while !head.windows(2).any(|w| w == b"\r\n") {
                    match client.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => head.extend_from_slice(&chunk[..n]),
                    }
                }
                let request_line = String::from_utf8_lossy(&head);
                let request_line = request_line.lines().next().unwrap_or_default();
                if request_line.split(' ').nth(1) == Some(fail_path) {
                    let body = r#"{"error":"injected failure"}"#;
                    let response = format!(
                        "HTTP/1.1 500 Internal Server Error\r\n\
                         content-type: application/json\r\n\
                         content-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = client.write_all(response.as_bytes()).await;
                    let _ = client.shutdown().await;
                    return;
                }
                let Ok(mut upstream) = UnixStream::connect(&daemon_socket).await else {
                    return;
                };
                if upstream.write_all(&head).await.is_err() {
                    return;
                }
                let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
            });
        }
    });
    (dir, proxy_socket)
}

/// After compaction and on resume the hook makes one context request, to
/// `/v1/context/session-start`, and none to `/v1/context/pre-compact`: a proxy
/// failing that path changes nothing, and nothing is logged.
#[cfg(unix)]
#[tokio::test]
async fn session_start_compact_makes_no_pre_compact_request() {
    let daemon = Daemon::start().await;
    seed_compaction_context(&daemon).await;
    let (_proxy_dir, proxy_socket) =
        start_fault_proxy(daemon.socket_path.clone(), "/v1/context/pre-compact");

    for source in ["compact", "resume"] {
        let (ok, stdout, stderr) = daemon
            .run_hook_on(
                &proxy_socket,
                "session-start",
                &json!({ "session_id": SESSION, "cwd": REPO_ROOT, "source": source }).to_string(),
            )
            .await;
        assert!(ok, "session-start ({source}) should exit 0");
        let v: Value = serde_json::from_str(&stdout).expect("stdout is JSON");
        assert_eq!(
            v["hookSpecificOutput"]["additionalContext"],
            format!("{}{SUMMARY_SECTION}", startup_context()),
            "source {source}"
        );
        assert!(stderr.is_empty(), "source {source}: stderr {stderr:?}");
    }

    daemon.join().await;
}

/// After compaction in an empty project there is nothing to inject: no
/// envelope, exit 0.
#[tokio::test]
async fn session_start_compact_empty_prints_nothing() {
    let daemon = Daemon::start().await;
    let (ok, stdout) = daemon
        .run_hook(
            "session-start",
            &json!({ "session_id": SESSION, "cwd": REPO_ROOT, "source": "compact" }).to_string(),
        )
        .await;
    assert!(ok);
    assert!(stdout.is_empty(), "nothing to inject, got {stdout:?}");
    daemon.join().await;
}

/// (d) every hook exits 0 even on malformed stdin, and prints nothing.
#[tokio::test]
async fn malformed_stdin_still_exits_zero() {
    let daemon = Daemon::start().await;
    for hook_type in [
        "session-start",
        "post-tool-use",
        "post-tool-use-failure",
        "user-prompt-submit",
        "subagent-stop",
        "stop",
        "session-end",
        "pre-compact",
    ] {
        let (ok, stdout) = daemon.run_hook(hook_type, "{ this is not json").await;
        assert!(ok, "{hook_type} must exit 0 on malformed stdin");
        assert!(
            stdout.is_empty(),
            "{hook_type} prints nothing on malformed stdin, got {stdout:?}"
        );
    }
    daemon.join().await;
}

/// An unknown hook type also exits 0 (logged to stderr).
#[tokio::test]
async fn unknown_hook_type_exits_zero() {
    let daemon = Daemon::start().await;
    let (ok, stdout) = daemon
        .run_hook("not-a-hook", &json!({ "cwd": REPO_ROOT }).to_string())
        .await;
    assert!(ok);
    assert!(stdout.is_empty());
    daemon.join().await;
}

/// Latency: a warm hook dispatch (daemon already up) completes well within a
/// generous bound. Logs the measured warm + cold-ish values.
#[tokio::test]
async fn warm_hook_latency_is_bounded() {
    let daemon = Daemon::start().await;

    let ctx = json!({
        "session_id": SESSION, "cwd": REPO_ROOT,
        "tool_name": "Read", "tool_input": { "file_path": "/x.rs" }
    })
    .to_string();

    // First call also pays process spawn + first-connection cost ("cold-ish":
    // the daemon is up, but this is the first hook process).
    let cold_start = Instant::now();
    let (ok, _) = daemon.run_hook("post-tool-use", &ctx).await;
    assert!(ok);
    let cold = cold_start.elapsed();

    // Warm: subsequent calls with the daemon and DB already warm.
    let mut warmest = Duration::from_secs(60);
    for _ in 0..5 {
        let t = Instant::now();
        let (ok, _) = daemon.run_hook("post-tool-use", &ctx).await;
        assert!(ok);
        warmest = warmest.min(t.elapsed());
    }

    eprintln!(
        "[latency] cold-ish first hook process: {cold:?}; warmest of 5 subsequent: {warmest:?}"
    );
    // Generous bound: process spawn + UDS round trip over a debug build. The APS
    // warm target is <10ms for the in-daemon dispatch itself; this measures the
    // whole child process, so we assert a much looser ceiling.
    assert!(
        warmest < Duration::from_secs(2),
        "warm hook process took {warmest:?}, expected < 2s"
    );

    daemon.join().await;
}

/// KFIT-002: the PostToolUse payload Claude Code actually sends carries the
/// tool's output in `tool_response` (not `tool_result`). It must land in the
/// captured observation instead of being silently dropped.
#[tokio::test]
async fn post_tool_use_reads_claude_code_tool_response() {
    let daemon = Daemon::start().await;

    let ctx = json!({
        "session_id": SESSION,
        "transcript_path": "/tmp/kindling-hook-e2e/transcript.jsonl",
        "cwd": REPO_ROOT,
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "cargo test -p parser", "description": "Run parser tests" },
        "tool_response": {
            "stdout": "test result: ok. 12 passed; 0 failed",
            "stderr": "",
            "interrupted": false,
            "isImage": false
        },
        "tool_use_id": "toolu_01ABC",
    });
    let (ok, stdout) = daemon.run_hook("post-tool-use", &ctx.to_string()).await;
    assert!(ok, "hook should exit 0");
    assert!(
        stdout.is_empty(),
        "capture hook prints nothing, got {stdout:?}"
    );

    let store = daemon.open_store();
    let obs = store
        .query_observations(Some(&repo_scope()), None, None, 50)
        .expect("query observations");
    assert_eq!(obs.len(), 1, "exactly one observation should land");
    let o = &obs[0];
    assert_eq!(o.kind, ObservationKind::Command);
    assert_eq!(
        o.content, "Tool: Bash\n\n$ cargo test -p parser\n\ntest result: ok. 12 passed; 0 failed",
        "tool_response stdout is captured as text"
    );
    assert_eq!(o.provenance["hasError"], json!(false));

    daemon.join().await;
}

/// KFIT-002: the PostToolUseFailure payload Claude Code sends carries the
/// failure text in `error`. It lands as a failed tool observation whose
/// content and provenance record the error.
#[tokio::test]
async fn post_tool_use_failure_lands_claude_code_error() {
    let daemon = Daemon::start().await;

    let ctx = json!({
        "session_id": SESSION,
        "transcript_path": "/tmp/kindling-hook-e2e/transcript.jsonl",
        "cwd": REPO_ROOT,
        "hook_event_name": "PostToolUseFailure",
        "tool_name": "Bash",
        "tool_input": { "command": "cargo build" },
        "tool_use_id": "toolu_01DEF",
        "error": "Command failed with exit code 101",
        "is_interrupt": false,
    });
    let (ok, stdout) = daemon
        .run_hook("post-tool-use-failure", &ctx.to_string())
        .await;
    assert!(ok, "hook should exit 0");
    assert!(
        stdout.is_empty(),
        "capture hook prints nothing, got {stdout:?}"
    );

    let store = daemon.open_store();
    let obs = store
        .query_observations(Some(&repo_scope()), None, None, 50)
        .expect("query observations");
    assert_eq!(obs.len(), 1, "exactly one observation should land");
    let o = &obs[0];
    assert!(
        o.content
            .ends_with("Error: Command failed with exit code 101"),
        "error text is captured, got {:?}",
        o.content
    );
    assert_eq!(o.provenance["hasError"], json!(true));
    assert_eq!(o.provenance["toolName"], json!("Bash"));

    daemon.join().await;
}

/// A Claude Code PostToolUse payload for one Bash call with `stdout`.
fn tool_event(session_id: &str, tool_use_id: Option<&str>, stdout: &str) -> Value {
    let mut ctx = json!({
        "session_id": session_id,
        "cwd": REPO_ROOT,
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "cargo test" },
        "tool_response": { "stdout": stdout, "stderr": "" },
    });
    if let Some(id) = tool_use_id {
        ctx["tool_use_id"] = json!(id);
    }
    ctx
}

/// Every observation in the test project, any session.
fn all_observations(daemon: &Daemon) -> Vec<Observation> {
    daemon
        .open_store()
        .query_observations(None, None, None, 50)
        .expect("query observations")
}

/// #345: the same PostToolUse event delivered twice (a retried hook, or hooks
/// wired twice) is stored once, under its deterministic id.
#[tokio::test]
async fn duplicate_tool_event_is_stored_once() {
    let daemon = Daemon::start().await;

    let ctx = tool_event("s1", Some("toolu_01"), "ok").to_string();
    for _ in 0..2 {
        let (ok, _) = daemon.run_hook("post-tool-use", &ctx).await;
        assert!(ok, "hook should exit 0");
    }

    let obs = all_observations(&daemon);
    assert_eq!(obs.len(), 1, "a re-delivered tool event is stored once");
    // UUIDv5(KINDLING_HOOK_NAMESPACE, "claude-code:s1:toolu_01").
    assert_eq!(obs[0].id, "9058e31e-e2c9-5749-8ecc-f8d33cd4b31d");

    daemon.join().await;
}

/// #345: a forgotten tool event stays forgotten when Claude Code re-delivers
/// it. The first stored row wins, so the replay neither restores the content
/// nor stores a second copy: redaction only ever comes from an explicit
/// forget, never as a side effect of a replay.
#[tokio::test]
async fn redelivered_tool_event_does_not_undo_forget() {
    let daemon = Daemon::start().await;

    let ctx = tool_event("s1", Some("toolu_01"), "first output").to_string();
    let (ok, _) = daemon.run_hook("post-tool-use", &ctx).await;
    assert!(ok, "hook should exit 0");
    // UUIDv5(KINDLING_HOOK_NAMESPACE, "claude-code:s1:toolu_01").
    let id = "9058e31e-e2c9-5749-8ecc-f8d33cd4b31d";
    // Forget through the daemon's forget endpoint, as `kindling --via-daemon
    // forget` and the SDK do. The client is pinned to this test daemon's
    // socket and never spawns one, so it cannot reach a real daemon.
    let mut config = kindling_client::ClientConfig::defaults().expect("client config");
    config.socket_path = daemon.socket_path.clone();
    config.project_root = REPO_ROOT.to_string();
    config.spawn = kindling_client::Spawner::custom(|| {
        Err(std::io::Error::other("e2e: never spawn a daemon"))
    });
    kindling_client::Client::with_config(config)
        .forget(id)
        .await
        .expect("forget the stored event");

    // The same event again, and a re-send whose content differs.
    let resend = tool_event("s1", Some("toolu_01"), "second output").to_string();
    for payload in [&ctx, &resend] {
        let (ok, _) = daemon.run_hook("post-tool-use", payload).await;
        assert!(ok, "hook should exit 0");
    }

    // `all_observations` skips redacted rows, so it must now be empty: the
    // replay stored no second, unredacted copy.
    assert!(
        all_observations(&daemon).is_empty(),
        "a replay stores no second copy"
    );
    let row = daemon
        .open_store()
        .get_observation_by_id(id)
        .expect("look up the forgotten row")
        .expect("the forgotten row still exists");
    assert!(row.redacted, "the forgotten row stays redacted");
    assert_eq!(row.content, "[redacted]");

    daemon.join().await;
}

/// #345: events with different `tool_use_id`s in one session, or the same
/// `tool_use_id` in different sessions, are distinct rows.
#[tokio::test]
async fn distinct_tool_events_are_stored_separately() {
    let daemon = Daemon::start().await;

    for (session, tool_use) in [("s1", "toolu_01"), ("s1", "toolu_02"), ("s2", "toolu_01")] {
        let ctx = tool_event(session, Some(tool_use), "ok").to_string();
        let (ok, _) = daemon.run_hook("post-tool-use", &ctx).await;
        assert!(ok, "hook should exit 0");
    }

    let mut ids: Vec<String> = all_observations(&daemon)
        .into_iter()
        .map(|o| o.id)
        .collect();
    ids.sort();
    assert_eq!(
        ids,
        [
            "13d0b892-40fe-561b-81ba-7a1ff0b59e11",
            "9058e31e-e2c9-5749-8ecc-f8d33cd4b31d",
            "9edbfb99-977e-56d9-a8da-f91d7269992f",
        ]
    );

    daemon.join().await;
}

/// #345: a tool event without `tool_use_id`, or without `session_id`, keeps a
/// random id, so sending it twice stores two rows.
#[tokio::test]
async fn tool_event_without_ids_keeps_random_ids() {
    let daemon = Daemon::start().await;

    let no_tool_use = tool_event("s1", None, "ok");
    let mut no_session = tool_event("s1", Some("toolu_01"), "ok");
    no_session.as_object_mut().unwrap().remove("session_id");
    let empty_session = tool_event("", Some("toolu_02"), "ok");
    for ctx in [&no_tool_use, &no_session, &empty_session] {
        for _ in 0..2 {
            let (ok, _) = daemon.run_hook("post-tool-use", &ctx.to_string()).await;
            assert!(ok, "hook should exit 0");
        }
    }

    let obs = all_observations(&daemon);
    assert_eq!(obs.len(), 6, "each delivery is its own row");
    for o in &obs {
        assert!(
            !o.id.starts_with("9058e31e") && !o.id.starts_with("9edbfb99"),
            "no derived id without both values: {}",
            o.id
        );
    }

    daemon.join().await;
}

/// #345: the first stored row wins. A re-send with the same ids but different
/// tool output leaves the first row's content unchanged.
#[tokio::test]
async fn first_stored_tool_event_wins() {
    let daemon = Daemon::start().await;

    let first = tool_event("s1", Some("toolu_01"), "first output").to_string();
    let second = tool_event("s1", Some("toolu_01"), "second output").to_string();
    for ctx in [&first, &second] {
        let (ok, _) = daemon.run_hook("post-tool-use", ctx).await;
        assert!(ok, "hook should exit 0");
    }

    let obs = all_observations(&daemon);
    assert_eq!(obs.len(), 1);
    assert_eq!(obs[0].content, "Tool: Bash\n\n$ cargo test\n\nfirst output");

    daemon.join().await;
}

/// GH-169: padded Basic and Bearer credentials must be wholly redacted on the
/// capture path. The service masker ignores tokens shorter than 20 characters,
/// so a hook that keeps the text before a base64 `=` would persist the secret.
#[tokio::test]
async fn capture_path_redacts_padded_and_unpadded_credentials() {
    let daemon = Daemon::start().await;
    let secret_text = "use Basic abcdefghij== then Bearer abcdefghij== then Bearer abcdefghij then Bearer abcdefghijklmnopqrstuvwxyz";
    let redacted = "use [REDACTED] then [REDACTED] then [REDACTED] then [REDACTED]";

    let (ok, _) = daemon
        .run_hook(
            "user-prompt-submit",
            &json!({
                "session_id": SESSION,
                "cwd": REPO_ROOT,
                "content": secret_text
            })
            .to_string(),
        )
        .await;
    assert!(ok, "user-prompt-submit should exit 0");

    let (ok, _) = daemon
        .run_hook(
            "post-tool-use",
            &json!({
                "session_id": SESSION,
                "cwd": REPO_ROOT,
                "tool_name": "Bash",
                "tool_input": { "command": "true" },
                "tool_response": { "stdout": secret_text, "stderr": "" }
            })
            .to_string(),
        )
        .await;
    assert!(ok, "post-tool-use should exit 0");

    let store = daemon.open_store();
    let obs = store
        .query_observations(Some(&repo_scope()), None, None, 50)
        .expect("query observations");
    assert_eq!(obs.len(), 2, "prompt and tool result should both land");

    let prompt = obs
        .iter()
        .find(|o| o.kind == ObservationKind::Message)
        .expect("user prompt observation");
    assert_eq!(prompt.content, redacted);

    let tool = obs
        .iter()
        .find(|o| o.kind == ObservationKind::Command)
        .expect("bash observation");
    assert_eq!(tool.content, format!("Tool: Bash\n\n$ true\n\n{redacted}"));
    assert!(!tool.content.contains("abcdefghij"));
    assert!(!prompt.content.contains("abcdefghijklmnopqrstuvwxyz"));

    daemon.join().await;
}

/// Issue #170: end-to-end tool capture sanitizes secrets, command variable
/// assignments, and URL credentials/query parameters across both persisted
/// content and provenance metadata.
#[tokio::test]
async fn post_tool_use_sanitizes_command_assignments_urls_and_provenance_end_to_end() {
    let daemon = Daemon::start().await;

    // 1. Bash command with leading variable assignments followed by executable.
    let bash_with_cmd = json!({
        "session_id": SESSION,
        "cwd": REPO_ROOT,
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": {
            "command": "API_KEY=abcdef123456789 CUSTOM_SECRET=mysecretval123 cargo test -p parser"
        },
        "tool_response": {
            "stdout": "connected to https://user:pass12345@example.com/api?token=abcdef123456789",
            "stderr": "",
            "exitCode": 0
        }
    });
    let (ok, stdout) = daemon
        .run_hook("post-tool-use", &bash_with_cmd.to_string())
        .await;
    assert!(ok);
    assert!(stdout.is_empty());

    // 2. Bash command containing only variable assignments (no executable to persist).
    let bash_assign_only = json!({
        "session_id": SESSION,
        "cwd": REPO_ROOT,
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": {
            "command": "ONLY_ASSIGN=onlyassignsecret123"
        },
        "tool_response": {
            "stdout": "ok",
            "stderr": ""
        }
    });
    let (ok, _) = daemon
        .run_hook("post-tool-use", &bash_assign_only.to_string())
        .await;
    assert!(ok);

    // 3. WebFetch with URL credentials, query string, and fragment.
    let webfetch = json!({
        "session_id": SESSION,
        "cwd": REPO_ROOT,
        "hook_event_name": "PostToolUse",
        "tool_name": "WebFetch",
        "tool_input": {
            "url": "https://admin:urlpassword123@example.com/v1/Auth?api_key=urlquerysecret123&state=xyz#section"
        },
        "tool_result": "fetched body with Bearer bearer_token_value_1234567890"
    });
    let (ok, _) = daemon
        .run_hook("post-tool-use", &webfetch.to_string())
        .await;
    assert!(ok);

    // 4. WebSearch + PostToolUseFailure with secret in query and URL in error.
    let websearch_fail = json!({
        "session_id": SESSION,
        "cwd": REPO_ROOT,
        "hook_event_name": "PostToolUseFailure",
        "tool_name": "WebSearch",
        "tool_input": {
            "query": "password=searchsecret123 https://user:pw@example.com/search?q=privatequery"
        },
        "error": "request to https://user:errpw@example.com/callback?code=errcode123 failed with token=errtokensecret123"
    });
    let (ok, _) = daemon
        .run_hook("post-tool-use-failure", &websearch_fail.to_string())
        .await;
    assert!(ok);

    let store = daemon.open_store();
    let obs = store
        .query_observations(Some(&repo_scope()), None, None, 50)
        .expect("query observations");
    assert_eq!(obs.len(), 4);

    // Verify no persisted observation leaks any sensitive substring in content or provenance.
    let forbidden = [
        "abcdef123456789",
        "mysecretval123",
        "pass12345",
        "onlyassignsecret123",
        "urlpassword123",
        "urlquerysecret123",
        "bearer_token_value_1234567890",
        "searchsecret123",
        "privatequery",
        "errpw",
        "errcode123",
        "errtokensecret123",
    ];
    for o in &obs {
        let prov_str = serde_json::to_string(&o.provenance).unwrap();
        for needle in forbidden {
            assert!(!o.content.contains(needle));
            assert!(!prov_str.contains(needle));
        }
    }

    // Check specific provenance fields across the persisted observations.
    let bash_cmd_obs = obs
        .iter()
        .find(|o| o.content.contains("cargo test -p parser"))
        .expect("bash with executable observation");
    assert_eq!(bash_cmd_obs.provenance["command"], json!("cargo"));

    let bash_assign_obs = obs
        .iter()
        .find(|o| o.content.contains("ONLY_ASSIGN="))
        .expect("bash assignment-only observation");
    assert!(bash_assign_obs.provenance.get("command").is_none());

    let webfetch_obs = obs
        .iter()
        .find(|o| o.provenance["toolName"] == json!("WebFetch"))
        .expect("webfetch observation");
    assert_eq!(
        webfetch_obs.provenance["url"],
        json!("https://example.com/v1/Auth")
    );
    assert!(webfetch_obs
        .content
        .contains("URL: https://example.com/v1/Auth"));

    let websearch_obs = obs
        .iter()
        .find(|o| o.provenance["toolName"] == json!("WebSearch"))
        .expect("websearch failure observation");
    assert_eq!(websearch_obs.provenance["hasError"], json!(true));
    assert_eq!(
        websearch_obs.provenance["query"],
        json!("password=[REDACTED] https://example.com/search")
    );

    daemon.join().await;
}

/// A daemon that accepts the connection and then never answers must not hold
/// a capture hook past Claude Code's 5 s hook timeout (#341): the client's
/// request deadline fires, the hook logs it, and the process still exits 0.
#[cfg(unix)]
#[tokio::test]
async fn capture_hook_exits_zero_within_budget_when_daemon_stalls() {
    /// The plugin's `timeout` for capture hooks (`hooks.json`).
    const CAPTURE_HOOK_BUDGET: Duration = Duration::from_secs(5);

    let home = tempfile::tempdir().unwrap();
    let socket_path = home.path().join("stalled.sock");
    let listener = tokio::net::UnixListener::bind(&socket_path).expect("bind stalled socket");
    tokio::spawn(async move {
        // Accept and hold every connection without ever responding.
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });

    let ctx = json!({
        "session_id": SESSION, "cwd": REPO_ROOT,
        "tool_name": "Read", "tool_input": { "file_path": "/x.rs" }
    })
    .to_string();

    let start = Instant::now();
    let child = Command::new(env!("CARGO_BIN_EXE_kindling"))
        .args(["hook", "post-tool-use"])
        .env("HOME", home.path())
        .env("KINDLING_SOCK", &socket_path)
        .env("KINDLING_REPO_ROOT", REPO_ROOT)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn kindling hook");
    let output = output_within(child, ctx.as_bytes(), HOOK_TIMEOUT)
        .await
        .expect("hook hung on a stalled daemon: no request deadline");
    let elapsed = start.elapsed();

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "hook must exit 0; stderr: {stderr}"
    );
    assert!(
        output.stdout.is_empty(),
        "capture hook prints nothing on failure"
    );
    assert!(
        elapsed < CAPTURE_HOOK_BUDGET,
        "hook took {elapsed:?}, past Claude Code's {CAPTURE_HOOK_BUDGET:?} capture timeout"
    );
    assert!(
        stderr.contains("timed out after"),
        "hook should log the request timeout, got: {stderr}"
    );
    // #346: the event is not lost: it waits in the hook spool for replay.
    assert!(
        stderr.contains("spooled: daemon unreachable"),
        "hook should spool the event, got: {stderr}"
    );
    assert_eq!(
        spool_entries(&hook_spool(home.path(), &socket_path)).len(),
        1,
        "the stalled event is spooled"
    );
}

// ---- Project-scoped recall (#343) -------------------------------------------

/// A subdirectory of the project. `KINDLING_REPO_ROOT` is `REPO_ROOT` and this
/// is beneath it, so the hook still routes to `REPO_ROOT`'s database.
const SUBDIR: &str = "/tmp/kindling-hook-e2e/repo/crates/sub";

/// Store a row the way the hooks did before #343: `repoId` is the raw
/// subdirectory, not the project root.
fn insert_pre_change_subdir_row(store: &SqliteKindlingStore, id: &str, content: &str) {
    store
        .insert_observation(&Observation {
            id: id.to_string(),
            kind: ObservationKind::Command,
            content: content.to_string(),
            provenance: serde_json::Map::new(),
            ts: SEEDED_TS,
            scope_ids: ScopeIds {
                session_id: Some("prior".to_string()),
                repo_id: Some(SUBDIR.to_string()),
                ..Default::default()
            },
            redacted: false,
        })
        .expect("insert observation");
}

/// Every capture hook run from a subdirectory stores the project root as
/// `repoId` and the raw working directory as `provenance.cwd`.
#[tokio::test]
async fn capture_from_a_subdirectory_stores_the_project_root() {
    let daemon = Daemon::start().await;

    for (hook_type, extra) in capture_events() {
        let mut ctx = json!({ "session_id": SESSION, "cwd": SUBDIR });
        ctx.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let (ok, _) = daemon.run_hook(hook_type, &ctx.to_string()).await;
        assert!(ok, "{hook_type} should exit 0");
    }

    let obs = all_observations(&daemon);
    assert_eq!(obs.len(), capture_events().len());
    for o in &obs {
        assert_eq!(o.scope_ids.repo_id.as_deref(), Some(REPO_ROOT), "{o:?}");
        assert_eq!(o.provenance["cwd"], json!(SUBDIR), "{o:?}");
    }

    daemon.join().await;
}

/// SessionStart run from the project root injects work captured in a
/// subdirectory, both by today's hooks and by hooks from before #343.
#[tokio::test]
async fn session_start_injects_work_captured_in_a_subdirectory() {
    let daemon = Daemon::start().await;

    let ctx = json!({
        "session_id": "prior",
        "cwd": SUBDIR,
        "tool_name": "Bash",
        "tool_input": { "command": "make newmarker" },
    });
    assert!(daemon.run_hook("post-tool-use", &ctx.to_string()).await.0);
    insert_pre_change_subdir_row(&daemon.open_store(), "obs-old", "make oldmarker");

    let ctx = session_start_context(&daemon, "startup").await;
    assert!(ctx.contains("make newmarker"), "new capture missing: {ctx}");
    assert!(
        ctx.contains("make oldmarker"),
        "pre-#343 row missing: {ctx}"
    );

    daemon.join().await;
}

/// After compaction and on resume, a pin and a session summary scoped to a
/// subdirectory (`repoId` of the pre-#343 shape) are injected.
#[tokio::test]
async fn compact_and_resume_inject_subdirectory_pins_and_summaries() {
    let daemon = Daemon::start().await;
    let store = daemon.open_store();
    insert_pre_change_subdir_row(&store, "obs-old", "make oldmarker");
    let subdir_scope = ScopeIds {
        repo_id: Some(SUBDIR.to_string()),
        ..Default::default()
    };
    store
        .insert_pin(&Pin {
            id: "pin-old".to_string(),
            target_type: PinTargetType::Observation,
            target_id: "obs-old".to_string(),
            reason: Some("subdir pin".to_string()),
            created_at: SEEDED_TS,
            expires_at: None,
            scope_ids: subdir_scope.clone(),
        })
        .expect("insert pin");
    store
        .create_capsule(&Capsule {
            id: "cap-old".to_string(),
            kind: kindling_types::CapsuleType::Session,
            intent: "subdir session".to_string(),
            status: CapsuleStatus::Closed,
            opened_at: SEEDED_TS,
            closed_at: Some(SEEDED_TS + 1),
            scope_ids: ScopeIds {
                session_id: Some("prior".to_string()),
                ..subdir_scope
            },
            observation_ids: Vec::new(),
            summary_id: None,
        })
        .expect("create capsule");
    store
        .insert_summary(&kindling_types::Summary {
            id: "sum-old".to_string(),
            capsule_id: "cap-old".to_string(),
            content: "Summary of subdir work".to_string(),
            confidence: 0.5,
            created_at: SEEDED_TS + 1,
            evidence_refs: Vec::new(),
        })
        .expect("insert summary");

    for source in ["compact", "resume"] {
        let ctx = session_start_context(&daemon, source).await;
        assert!(ctx.contains("subdir pin"), "{source}: pin missing: {ctx}");
        assert!(
            ctx.contains("Summary of subdir work"),
            "{source}: summary missing: {ctx}"
        );
    }

    daemon.join().await;
}

// ---- Hook spool (#346) --------------------------------------------------------

/// The capture spool for `REPO_ROOT` under `home` (the hook's `HOME`), bound
/// to the daemon destination `socket`. These tests drive hooks over a
/// non-default socket, so the spool is destination-qualified (see
/// `hook::capture_spool::hook_spool_path_for_client`): the filename carries the
/// destination hash rather than the historic `hook-spool.ndjson`.
fn hook_spool(home: &Path, socket: &Path) -> PathBuf {
    let destination = format!("uds:{}", socket.display());
    home.join(".kindling")
        .join("projects")
        .join(kindling_store::project_id(REPO_ROOT))
        .join(format!(
            "hook-spool-{}.ndjson",
            kindling_store::project_id(&destination)
        ))
}

/// The socket the outage helpers point a hook at to simulate a downed daemon.
fn outage_socket(home: &Path) -> PathBuf {
    home.join("no-daemon.sock")
}

/// The parsed lines of an NDJSON spool file (none when it is missing).
fn spool_entries(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("spool line is JSON"))
        .collect()
}

/// `(id, ts)` of a spool entry's observation.
fn spooled_id_ts(entry: &Value) -> (String, i64) {
    let id = entry["input"]["id"]
        .as_str()
        .expect("spooled id")
        .to_string();
    let ts = entry["input"]["ts"].as_i64().expect("spooled ts");
    (id, ts)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// Run `kindling hook <hook_type>` with `HOME=home`, the daemon socket
/// `socket`, and `KINDLING_BIN` pointing at a binary that does not exist, so
/// a hook that finds no daemon cannot start one. Returns (exit_ok, stderr).
async fn run_hook_with_home(
    home: &Path,
    socket: &Path,
    hook_type: &str,
    stdin_json: &str,
) -> (bool, String) {
    let child = Command::new(env!("CARGO_BIN_EXE_kindling"))
        .arg("hook")
        .arg(hook_type)
        .env("HOME", home)
        .env("KINDLING_SOCK", socket)
        .env("KINDLING_REPO_ROOT", REPO_ROOT)
        .env("KINDLING_BIN", home.join("no-such-kindling"))
        .env("TZ", "UTC")
        .env_remove("KINDLING_MAX_CONTEXT")
        .env_remove("KINDLING_DB_PATH")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn kindling hook");
    let output = output_within(child, stdin_json.as_bytes(), HOOK_TIMEOUT)
        .await
        .unwrap_or_else(|| panic!("hook {hook_type} timed out"));
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    record_hook_stderr(&stderr);
    assert!(
        output.stdout.is_empty(),
        "a capture hook prints nothing on stdout"
    );
    (output.status.success(), stderr)
}

/// A capture hook with no daemon reachable, as the hook would see it during
/// an outage. Asserts it exits 0 and says it spooled.
async fn run_hook_during_outage(home: &Path, hook_type: &str, stdin_json: &str) {
    run_hook_during_outage_on(home, &outage_socket(home), hook_type, stdin_json).await;
}

/// [`run_hook_during_outage`] against a specific socket, so a backlog can be
/// queued against the same destination a later (recovering) hook will use.
async fn run_hook_during_outage_on(home: &Path, socket: &Path, hook_type: &str, stdin_json: &str) {
    let (ok, stderr) = run_hook_with_home(home, socket, hook_type, stdin_json).await;
    assert!(ok, "{hook_type} exits 0 during an outage");
    assert!(
        stderr.contains("spooled: daemon unreachable"),
        "{hook_type}: {stderr}"
    );
}

/// #346: during an outage every capture hook exits 0 and keeps its event in
/// the project's hook spool, masked, with a stable id and its capture time.
/// The first capture hook that reaches the daemon afterwards replays the
/// backlog: each spooled event is stored exactly once, with its capture
/// `ts`, and a stale copy of the spool replayed again stores nothing twice.
#[tokio::test]
async fn outage_events_spool_and_replay_once_with_their_capture_time() {
    let home = tempfile::tempdir().unwrap();
    let token = format!("ghp_{}", "a".repeat(36));
    let before = now_ms();
    for (hook_type, extra) in capture_events() {
        let mut payload = json!({ "session_id": SESSION, "cwd": REPO_ROOT });
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        if hook_type == "user-prompt-submit" {
            payload["prompt"] = json!(format!("deploy with {token}"));
        }
        run_hook_during_outage(home.path(), hook_type, &payload.to_string()).await;
    }
    let after = now_ms();

    let spool = hook_spool(home.path(), &outage_socket(home.path()));
    let raw = std::fs::read_to_string(&spool).expect("the hook spool was written");
    assert!(!raw.contains(&token), "the fake secret is masked on disk");
    assert!(raw.contains("[REDACTED]"), "{raw}");
    let entries = spool_entries(&spool);
    assert_eq!(entries.len(), 4, "one entry per capture hook: {raw}");
    let spooled: Vec<(String, i64)> = entries.iter().map(spooled_id_ts).collect();
    for (id, ts) in &spooled {
        assert!(!id.is_empty());
        assert!(
            (before..=after).contains(ts),
            "ts {ts} is the capture time ({before}..={after})"
        );
    }
    let stale = raw.clone();

    // The daemon comes back, later than every capture, on the same socket the
    // outage pointed at so the destination-bound spool replays.
    tokio::time::sleep(Duration::from_millis(20)).await;
    let daemon = Daemon::start_on(outage_socket(home.path())).await;
    let replayed_after = now_ms();
    let prompt = json!({ "session_id": SESSION, "cwd": REPO_ROOT, "prompt": "back online" });
    let (ok, stderr) = run_hook_with_home(
        home.path(),
        &daemon.socket_path,
        "user-prompt-submit",
        &prompt.to_string(),
    )
    .await;
    assert!(ok, "the replaying hook exits 0");
    assert!(!stderr.contains("spooled"), "{stderr}");
    assert!(spool_entries(&spool).is_empty(), "the spool is drained");

    let store = daemon.open_store();
    for (id, ts) in &spooled {
        let row = store
            .get_observation_by_id(id)
            .expect("look up a replayed row")
            .unwrap_or_else(|| panic!("spooled {id} was replayed"));
        assert_eq!(row.ts, *ts, "{id} keeps its capture time");
        assert!(row.ts < replayed_after);
        assert!(!row.content.contains(&token));
    }
    assert_eq!(all_observations(&daemon).len(), 5, "4 replayed + 1 new");

    // A stale copy of the spool (a crash before the drain's rewrite) is
    // replayed by the next hook and stores nothing twice.
    std::fs::write(&spool, stale).unwrap();
    let (ok, _) = run_hook_with_home(
        home.path(),
        &daemon.socket_path,
        "user-prompt-submit",
        &json!({ "session_id": SESSION, "cwd": REPO_ROOT, "prompt": "again" }).to_string(),
    )
    .await;
    assert!(ok);
    assert!(
        spool_entries(&spool).is_empty(),
        "the stale copy is drained"
    );
    assert_eq!(
        all_observations(&daemon).len(),
        6,
        "each spooled id is stored once"
    );

    daemon.join().await;
}

/// #346: two capture hooks running at once during an outage (parallel tool
/// calls) leave exactly two spool entries.
#[tokio::test]
async fn concurrent_outage_hooks_leave_two_entries() {
    retry_on_hook_budget(
        "concurrent_outage_hooks_leave_two_entries",
        concurrent_outage_scenario,
    )
    .await;
}

/// One attempt of [`concurrent_outage_hooks_leave_two_entries`].
async fn concurrent_outage_scenario() {
    let home = tempfile::tempdir().unwrap();
    let first = tool_event(SESSION, Some("toolu_par_1"), "one").to_string();
    let second = tool_event(SESSION, Some("toolu_par_2"), "two").to_string();
    tokio::join!(
        run_hook_during_outage(home.path(), "post-tool-use", &first),
        run_hook_during_outage(home.path(), "post-tool-use", &second),
    );

    let entries = spool_entries(&hook_spool(home.path(), &outage_socket(home.path())));
    assert_eq!(entries.len(), 2, "{entries:?}");
    let ids: std::collections::HashSet<String> =
        entries.iter().map(|e| spooled_id_ts(e).0).collect();
    assert_eq!(ids.len(), 2, "distinct ids: {ids:?}");
}

/// #346: with a healthy daemon and an empty spool, capture writes nothing to
/// disk: no spool, lock or status file.
#[tokio::test]
async fn healthy_capture_creates_no_spool_files() {
    let daemon = Daemon::start().await;
    let home = tempfile::tempdir().unwrap();
    for (hook_type, extra) in capture_events() {
        let mut payload = json!({ "session_id": SESSION, "cwd": REPO_ROOT });
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let (ok, stderr) = run_hook_with_home(
            home.path(),
            &daemon.socket_path,
            hook_type,
            &payload.to_string(),
        )
        .await;
        assert!(ok, "{hook_type} exits 0");
        assert!(!stderr.contains("spool"), "{hook_type}: {stderr}");
    }
    assert_eq!(all_observations(&daemon).len(), 4, "every event stored");
    assert!(
        !home.path().join(".kindling").exists(),
        "no spool, lock or status file under the kindling home"
    );

    daemon.join().await;
}

/// #346: a corrupt spool never stops capture while the daemon is healthy.
/// Malformed lines are skipped; a spool path that can't be read at all (here
/// a directory) makes the hook send its event directly.
#[tokio::test]
async fn corrupt_spool_does_not_stop_capture_with_a_healthy_daemon() {
    let daemon = Daemon::start().await;

    // Malformed lines.
    let home = tempfile::tempdir().unwrap();
    let spool = hook_spool(home.path(), &daemon.socket_path);
    std::fs::create_dir_all(spool.parent().unwrap()).unwrap();
    std::fs::write(&spool, "{not json\n\u{1}\u{2}\n{\"input\":\n").unwrap();
    let (ok, stderr) = run_hook_with_home(
        home.path(),
        &daemon.socket_path,
        "user-prompt-submit",
        &json!({ "session_id": SESSION, "cwd": REPO_ROOT, "prompt": "past junk" }).to_string(),
    )
    .await;
    assert!(ok, "{stderr}");
    assert!(!stderr.contains("error"), "{stderr}");

    // An unreadable spool: the path is a directory.
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(hook_spool(home.path(), &daemon.socket_path).join("not-a-file"))
        .unwrap();
    let (ok, stderr) = run_hook_with_home(
        home.path(),
        &daemon.socket_path,
        "user-prompt-submit",
        &json!({ "session_id": SESSION, "cwd": REPO_ROOT, "prompt": "past a broken spool" })
            .to_string(),
    )
    .await;
    assert!(ok, "{stderr}");
    assert!(
        stderr.contains("the hook spool failed") && stderr.contains("sending directly"),
        "{stderr}"
    );
    assert!(!stderr.contains("observation lost"), "{stderr}");

    let contents: Vec<String> = all_observations(&daemon)
        .into_iter()
        .map(|o| o.content)
        .collect();
    assert!(contents.contains(&"past junk".to_string()), "{contents:?}");
    assert!(
        contents.contains(&"past a broken spool".to_string()),
        "{contents:?}"
    );

    daemon.join().await;
}

/// #346 review F1: a backlog waits and the daemon never answers `/health`.
/// The capture hook still returns by its deadline (4.5 s after it starts,
/// plus process start-up and exit), and its event is in the spool behind
/// the backlog.
#[cfg(unix)]
#[tokio::test]
async fn capture_hook_meets_its_deadline_when_health_stalls_with_a_backlog() {
    let daemon = Daemon::start().await;
    let home = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let proxy_socket = dir.path().join("proxy.sock");

    // A prior outage against the recovering destination queues a backlog before
    // the proxy (that destination) starts listening.
    let earlier = json!({
        "session_id": SESSION, "cwd": REPO_ROOT, "prompt": "queued during an outage"
    });
    run_hook_during_outage_on(
        home.path(),
        &proxy_socket,
        "user-prompt-submit",
        &earlier.to_string(),
    )
    .await;
    let spool = hook_spool(home.path(), &proxy_socket);
    assert_eq!(spool_entries(&spool).len(), 1, "a backlog waits");

    let proxy = start_capsule_lookup_proxy(
        dir.path(),
        daemon.socket_path.clone(),
        LookupFault::StallHealth,
    )
    .await;
    let started = std::time::Instant::now();
    let (ok, stderr) = run_hook_with_home(
        home.path(),
        &proxy,
        "user-prompt-submit",
        &json!({ "session_id": SESSION, "cwd": REPO_ROOT, "prompt": "health stalls" }).to_string(),
    )
    .await;
    let elapsed = started.elapsed();
    assert!(ok, "{stderr}");
    assert!(
        elapsed < Duration::from_millis(4_900),
        "the hook took {elapsed:?}: {stderr}"
    );
    assert!(stderr.contains("spooled"), "{stderr}");
    let contents: Vec<String> = spool_entries(&spool)
        .iter()
        .map(|e| {
            e["input"]["content"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        })
        .collect();
    assert_eq!(
        contents,
        ["queued during an outage", "health stalls"],
        "the event is spooled behind the backlog"
    );

    daemon.join().await;
}

/// #346 + #372: an event forgotten after its first replay stays redacted when
/// a stale copy of the spool replays it again. The first stored row wins.
#[tokio::test]
async fn replay_of_a_forgotten_event_stays_redacted() {
    let home = tempfile::tempdir().unwrap();
    let ctx = tool_event(SESSION, Some("toolu_forget"), "remember me").to_string();
    run_hook_during_outage(home.path(), "post-tool-use", &ctx).await;
    let spool = hook_spool(home.path(), &outage_socket(home.path()));
    let stale = std::fs::read_to_string(&spool).unwrap();
    let (id, _) = spooled_id_ts(&spool_entries(&spool)[0]);

    // The daemon comes back on the same socket, so the destination-bound spool
    // replays.
    let daemon = Daemon::start_on(outage_socket(home.path())).await;
    let next = json!({ "session_id": SESSION, "cwd": REPO_ROOT, "prompt": "replay" });
    let (ok, _) = run_hook_with_home(
        home.path(),
        &daemon.socket_path,
        "user-prompt-submit",
        &next.to_string(),
    )
    .await;
    assert!(ok);
    assert!(daemon
        .open_store()
        .get_observation_by_id(&id)
        .unwrap()
        .is_some());

    let mut config = kindling_client::ClientConfig::defaults().expect("client config");
    config.socket_path = daemon.socket_path.clone();
    config.project_root = REPO_ROOT.to_string();
    config.spawn = kindling_client::Spawner::custom(|| {
        Err(std::io::Error::other("e2e: never spawn a daemon"))
    });
    kindling_client::Client::with_config(config)
        .forget(&id)
        .await
        .expect("forget the replayed event");

    std::fs::write(&spool, stale).unwrap();
    let (ok, _) = run_hook_with_home(
        home.path(),
        &daemon.socket_path,
        "user-prompt-submit",
        &json!({ "session_id": SESSION, "cwd": REPO_ROOT, "prompt": "replay again" }).to_string(),
    )
    .await;
    assert!(ok);
    assert!(spool_entries(&spool).is_empty());

    let row = daemon
        .open_store()
        .get_observation_by_id(&id)
        .unwrap()
        .expect("the forgotten row still exists");
    assert!(row.redacted, "the forgotten row stays redacted");
    assert_eq!(row.content, "[redacted]");
    assert!(
        !all_observations(&daemon).iter().any(|o| o.id == id),
        "no second, unredacted copy"
    );

    daemon.join().await;
}
