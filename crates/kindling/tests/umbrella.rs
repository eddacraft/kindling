//! Integration tests for the umbrella `kindling` binary — all three surfaces
//! (CLI, hook, serve) plus the `kindling-hook` symlink drop-in, driven through
//! the real executable via `CARGO_BIN_EXE_kindling`.
//!
//! The hook + serve surfaces stand up an in-process `kindling-server` daemon on
//! a temp Unix socket under a temp kindling home (the same harness the
//! `kindling-hook` e2e tests use), then invoke the umbrella with `KINDLING_SOCK`
//! pointed at it and assert the observation lands in the daemon's per-project
//! DB. DB routing is pinned with `KINDLING_REPO_ROOT` so it is deterministic.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use kindling_store::{project_db_path, SqliteKindlingStore};
use kindling_types::{ObservationKind, ScopeIds};
use serde_json::{json, Value};
use tempfile::TempDir;

/// Fixed project root for the hook surfaces (set as both `KINDLING_REPO_ROOT`
/// and the hook `cwd`, so the daemon routes to one deterministic per-project
/// DB).
const REPO_ROOT: &str = "/tmp/kindling-umbrella-e2e/repo";
const SESSION: &str = "sess-umbrella";
/// Bound for a single hook dispatch. A hung hook must fail the suite with a
/// bounded error, not stall it.
const HOOK_TIMEOUT: Duration = Duration::from_secs(30);

/// Path to the umbrella binary under test.
fn kindling_bin() -> &'static str {
    env!("CARGO_BIN_EXE_kindling")
}

// ---------------------------------------------------------------------------
// (1) CLI surface
// ---------------------------------------------------------------------------

/// `kindling --version` → exit 0 and a version line. This is the PORT-010 CI
/// smoke contract for the merged release; assert it explicitly.
#[test]
fn version_exits_zero_with_version_line() {
    let out = Command::new(kindling_bin())
        .arg("--version")
        .output()
        .expect("run kindling --version");
    assert!(
        out.status.success(),
        "`kindling --version` must exit 0, got {:?}",
        out.status.code()
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.starts_with("kindling ") && stdout.trim().len() > "kindling ".len(),
        "expected a `kindling <version>` line, got {stdout:?}"
    );
}

/// A CLI verb routes through clap to the in-process service: `log` then
/// `status --json` against a temp DB returns exit 0 and valid JSON with the row.
#[test]
fn cli_log_then_status_json() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("kindling.db");
    let db = db.to_string_lossy().into_owned();

    let log = Command::new(kindling_bin())
        .args(["log", "umbrella hello", "--db", &db, "--json"])
        .output()
        .expect("run kindling log");
    assert!(
        log.status.success(),
        "log failed: {}",
        String::from_utf8_lossy(&log.stderr)
    );

    let status = Command::new(kindling_bin())
        .args(["status", "--db", &db, "--json"])
        .output()
        .expect("run kindling status");
    assert!(status.status.success(), "status should exit 0");
    let v: Value = serde_json::from_str(&String::from_utf8_lossy(&status.stdout))
        .expect("status stdout is JSON");
    assert_eq!(v["counts"]["observations"], json!(1));
}

/// `kindling log` echoes observation content only after the service-boundary
/// masker has run (CodeQL rust/cleartext-logging #14).
#[test]
fn cli_log_echoes_already_redacted_content() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("kindling.db");
    let db = db.to_string_lossy().into_owned();

    let log = Command::new(kindling_bin())
        .args(["log", "api_key=abcdef123456789", "--db", &db])
        .output()
        .expect("run kindling log");
    assert!(
        log.status.success(),
        "log failed: {}",
        String::from_utf8_lossy(&log.stderr)
    );
    let stdout = String::from_utf8_lossy(&log.stdout);
    assert!(
        stdout.contains("api_key=[REDACTED]"),
        "CLI must echo the masked assignment, got {stdout:?}"
    );
    assert!(
        !stdout.contains("abcdef123456789"),
        "plaintext secret must not appear on stdout, got {stdout:?}"
    );
}

/// An unrecognized verb is a clap usage error → non-zero exit.
#[test]
fn cli_bad_verb_exits_nonzero() {
    let out = Command::new(kindling_bin())
        .arg("definitely-not-a-verb")
        .output()
        .expect("run kindling bad verb");
    assert!(
        !out.status.success(),
        "a bad verb must exit non-zero, got {:?}",
        out.status.code()
    );
}

// ---------------------------------------------------------------------------
// (2) + (3) Hook surface + symlink drop-in
// ---------------------------------------------------------------------------

/// `kindling hook post-tool-use` lands an observation in the daemon DB and
/// exits 0.
#[test]
fn hook_subcommand_lands_observation() {
    let daemon = Daemon::start();
    let ctx = post_tool_use_ctx();

    let out = daemon.run_umbrella(kindling_bin(), &["hook", "post-tool-use"], &ctx);
    assert!(out.status.success(), "hook should exit 0");

    assert_single_command_observation(&daemon);
}

/// `kindling hook <bad-type>` never blocks: exit 0 and the error is logged to
/// stderr in the Node format.
#[test]
fn hook_subcommand_bad_type_exits_zero_and_logs() {
    let daemon = Daemon::start();
    let out = daemon.run_umbrella(kindling_bin(), &["hook", "not-a-hook"], "{}");
    assert!(out.status.success(), "bad hook type must still exit 0");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("[kindling]") && stderr.contains("error:"),
        "expected a Node-format error log on stderr, got {stderr:?}"
    );
}

/// Malformed stdin on the live hook path: exit 0, nothing on stdout (the hook
/// protocol channel must stay clean), and a Node-format diagnostic on stderr.
#[test]
fn hook_subcommand_malformed_stdin_exits_zero_and_logs() {
    let daemon = Daemon::start();
    let out = daemon.run_umbrella(kindling_bin(), &["hook", "post-tool-use"], "{ not json");
    assert!(out.status.success(), "malformed stdin must still exit 0");
    assert!(
        out.stdout.is_empty(),
        "malformed stdin must print nothing to stdout, got {:?}",
        String::from_utf8_lossy(&out.stdout)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("[kindling]") && stderr.contains("error:"),
        "expected a Node-format error log on stderr, got {stderr:?}"
    );
}

/// A known field with an unexpected type costs only that field, not the event:
/// the prompt is still captured, the hook exits 0, and stderr names the
/// ignored field. `null` reads as absent, so it is captured without a warning.
#[test]
fn hook_subcommand_wrong_typed_field_still_captures() {
    let daemon = Daemon::start();

    let wrong_type = json!({
        "session_id": SESSION, "cwd": REPO_ROOT, "prompt": "hello",
        "tool_error": { "message": VALUE_MARKER },
    })
    .to_string();
    let out = daemon.run_umbrella(kindling_bin(), &["hook", "user-prompt-submit"], &wrong_type);
    assert!(out.status.success(), "hook should exit 0");
    assert!(
        out.stdout.is_empty(),
        "nothing on the hook protocol channel"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(
            "[kindling] UserPromptSubmit warning: ignored field(s) that could not be read: tool_error\n"
        ),
        "expected a warning naming the ignored field, got {stderr:?}"
    );
    assert!(
        !stderr.contains("error:"),
        "no error expected, got {stderr:?}"
    );
    assert!(
        !stderr.contains(VALUE_MARKER),
        "the warning names fields, never their values: {stderr:?}"
    );

    // The null-`cwd` hook routes to the fallback project below, which the
    // daemon has not opened yet. Open it first, as `Daemon::start` did for
    // `REPO_ROOT`, so the stderr check sees no lookup timeout warning (#631).
    let fallback_cwd = std::env::current_dir().unwrap();
    let fallback_root = kindling::hook::project_root(&fallback_cwd.to_string_lossy());
    daemon.warm_project(&fallback_root);
    let null_cwd =
        json!({ "session_id": SESSION, "cwd": null, "prompt": "hello again" }).to_string();
    let out = daemon.run_umbrella(kindling_bin(), &["hook", "user-prompt-submit"], &null_cwd);
    assert!(out.status.success(), "hook should exit 0");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.is_empty(),
        "null cwd is absent, not ignored: {stderr:?}"
    );

    // The wrong-typed payload routes to `REPO_ROOT`. With `cwd` absent the
    // hook falls back to its process cwd (inherited from this test) and
    // routes to that directory's project instead.
    for (root, content) in [
        (REPO_ROOT, "hello"),
        (fallback_root.as_str(), "hello again"),
    ] {
        let path = project_db_path(&daemon.kindling_home, root);
        let obs = SqliteKindlingStore::open(&path)
            .expect("open project db")
            .query_observations(None, None, None, 50)
            .expect("query observations");
        assert_eq!(obs.len(), 1, "one observation in the {root} project");
        assert_eq!(obs[0].kind, ObservationKind::Message);
        assert_eq!(obs[0].content, content);
        assert_eq!(obs[0].scope_ids.session_id.as_deref(), Some(SESSION));
    }
}

/// #511: a tool that never reads its result is still captured when that
/// result is valid JSON nested past serde_json's recursion limit, with the
/// tool name after the result as well as before it. A Bash result that
/// cannot be decoded (too deep, an out-of-range number, a lone surrogate)
/// costs only the result: the command is captured and stderr names the field
/// as unreadable, without calling it wrong-typed (#597).
#[test]
fn hook_subcommand_undecodable_tool_response_still_captures() {
    let daemon = Daemon::start();
    let deep = format!("{}{}", "[".repeat(200), "]".repeat(200));
    let read_first = format!(
        r#"{{"session_id":"{SESSION}","cwd":"{REPO_ROOT}","tool_name":"Read","tool_input":{{"file_path":"/repo/a.rs"}},"tool_response":{deep}}}"#
    );
    let read_last = format!(
        r#"{{"session_id":"{SESSION}","cwd":"{REPO_ROOT}","tool_input":{{"file_path":"/repo/b.rs"}},"tool_response":{deep},"tool_name":"Read"}}"#
    );
    for ctx in [&read_first, &read_last] {
        let out = daemon.run_umbrella(kindling_bin(), &["hook", "post-tool-use"], ctx);
        assert!(out.status.success(), "hook should exit 0");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.is_empty(),
            "an unused result is not reported: {stderr:?}"
        );
    }

    let bash_results = [
        ("nesting 200 deep", "ls", deep.clone()),
        ("out-of-range number", "pwd", r#"{"n":1e999}"#.to_string()),
        (
            "lone surrogate",
            "date",
            r#"{"content":"\ud800"}"#.to_string(),
        ),
    ];
    for (case, command, result) in &bash_results {
        let bash = format!(
            r#"{{"session_id":"{SESSION}","cwd":"{REPO_ROOT}","tool_response":{result},"tool_name":"Bash","tool_input":{{"command":"{command}"}}}}"#
        );
        let out = daemon.run_umbrella(kindling_bin(), &["hook", "post-tool-use"], &bash);
        assert!(out.status.success(), "{case}: hook should exit 0");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(
                "[kindling] PostToolUse warning: ignored field(s) that could not be read: tool_response\n"
            ),
            "{case}: expected a warning naming the unreadable result, got {stderr:?}"
        );
        assert!(
            !stderr.contains("unexpected type"),
            "{case}: an undecodable result is not a wrong-typed field: {stderr:?}"
        );
        assert!(
            !stderr.contains("error:"),
            "{case}: no error expected: {stderr:?}"
        );
    }

    let mut contents: Vec<String> = daemon
        .open_store()
        .query_observations(None, None, None, 50)
        .expect("query observations")
        .into_iter()
        .map(|o| o.content)
        .collect();
    contents.sort();
    assert_eq!(
        contents,
        [
            "Tool: Bash\n\n$ date",
            "Tool: Bash\n\n$ ls",
            "Tool: Bash\n\n$ pwd",
            "Tool: Read\n\nFile: /repo/a.rs",
            "Tool: Read\n\nFile: /repo/b.rs",
        ]
    );
}

/// A distinctive payload value that must never be echoed to stderr.
const VALUE_MARKER: &str = "LEAKPROBE-7f3a";

/// Stdin that is a JSON array, not an object, is rejected on the live hook
/// path: exit 0, nothing on stdout, nothing stored, and the parse error on
/// stderr.
#[test]
fn hook_subcommand_array_stdin_is_rejected() {
    let daemon = Daemon::start();
    let array = json!([SESSION, REPO_ROOT, "Read"]).to_string();
    let out = daemon.run_umbrella(kindling_bin(), &["hook", "user-prompt-submit"], &array);
    assert!(out.status.success(), "array stdin must still exit 0");
    assert!(
        out.stdout.is_empty(),
        "nothing on the hook protocol channel"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.starts_with("[kindling] UserPromptSubmit error: failed to parse stdin: expected a hook object at line "),
        "expected a fixed diagnostic category and location, got {stderr:?}"
    );
    let path = project_db_path(&daemon.kindling_home, REPO_ROOT);
    let stored = if path.exists() {
        SqliteKindlingStore::open(&path)
            .expect("open project db")
            .query_observations(None, None, None, 50)
            .expect("query observations")
            .len()
    } else {
        0
    };
    assert_eq!(stored, 0, "array stdin must store nothing");
}

/// Trailing input after the JSON object is rejected on the live hook path:
/// exit 0, nothing on stdout, nothing stored, and the parse error on stderr.
#[test]
fn hook_subcommand_trailing_input_is_rejected() {
    let daemon = Daemon::start();
    let payload = format!(
        "{} x",
        json!({ "session_id": SESSION, "cwd": REPO_ROOT, "prompt": "hello" })
    );
    let out = daemon.run_umbrella(kindling_bin(), &["hook", "user-prompt-submit"], &payload);
    assert!(out.status.success(), "trailing input must still exit 0");
    assert!(
        out.stdout.is_empty(),
        "nothing on the hook protocol channel"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("[kindling] UserPromptSubmit error: failed to parse stdin:"),
        "expected the parse error on stderr, got {stderr:?}"
    );
    let path = project_db_path(&daemon.kindling_home, REPO_ROOT);
    let stored = if path.exists() {
        SqliteKindlingStore::open(&path)
            .expect("open project db")
            .query_observations(None, None, None, 50)
            .expect("query observations")
            .len()
    } else {
        0
    };
    assert_eq!(stored, 0, "trailing input must store nothing");
}

/// A value under a key the hook does not know is skipped unread, as the old
/// derived parser did, so content `serde_json::Value` cannot hold (a lone
/// surrogate, invalid UTF-8, an out-of-range number, very deep nesting) does
/// not cost the event.
#[test]
fn hook_subcommand_skips_unrepresentable_unknown_values() {
    let daemon = Daemon::start();
    let mut invalid_utf8 = br#""h_i""#.to_vec();
    invalid_utf8[2] = 0xFF;
    let deep = format!("{}{}", "[".repeat(200), "]".repeat(200));
    let cases: [(&str, Vec<u8>); 4] = [
        ("lone surrogate", br#""\ud800""#.to_vec()),
        ("invalid UTF-8", invalid_utf8),
        ("out-of-range number", b"1e999".to_vec()),
        ("nesting 200 deep", deep.into_bytes()),
    ];
    for (i, (case, unknown)) in cases.iter().enumerate() {
        let mut payload =
            format!(r#"{{"session_id":"{SESSION}","cwd":"{REPO_ROOT}","prompt":"case-{i}","zzz":"#)
                .into_bytes();
        payload.extend_from_slice(unknown);
        payload.push(b'}');
        let out = daemon.run_umbrella(kindling_bin(), &["hook", "user-prompt-submit"], &payload);
        assert!(out.status.success(), "{case}: hook should exit 0");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.is_empty(), "{case}: unexpected stderr {stderr:?}");
    }

    let path = project_db_path(&daemon.kindling_home, REPO_ROOT);
    let mut stored: Vec<String> = SqliteKindlingStore::open(&path)
        .expect("open project db")
        .query_observations(None, None, None, 50)
        .expect("query observations")
        .into_iter()
        .map(|obs| obs.content)
        .collect();
    stored.sort();
    assert_eq!(stored, ["case-0", "case-1", "case-2", "case-3"]);
}

/// Non-UTF-8 `argv[2]` must not panic in `std::env::args()` before the hook
/// always-zero handler. Unix-only: Windows `OsString` is WTF-8 and this
/// byte sequence is not a representable process argument there.
#[cfg(unix)]
#[test]
fn hook_subcommand_non_utf8_type_exits_zero() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let out = Command::new(kindling_bin())
        .arg("hook")
        .arg(OsStr::from_bytes(b"\xff"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run kindling hook with non-UTF-8 type");
    assert!(
        out.status.success(),
        "non-UTF-8 hook type must still exit 0, got {:?}",
        out.status.code()
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("[kindling]") && stderr.contains("error:"),
        "expected a Node-format error log on stderr, got {stderr:?}"
    );
}

/// Non-UTF-8 `argv[0]` (an executable path whose directory is not UTF-8) must
/// not panic while inspecting the program name. The `kindling-hook` drop-in
/// still reaches the always-zero handler.
#[cfg(unix)]
#[test]
fn hook_dropin_non_utf8_argv0_exits_zero() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::process::CommandExt;

    let out = Command::new(kindling_bin())
        .arg0(OsStr::from_bytes(b"/\xff/kindling-hook"))
        .arg("not-a-hook")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run kindling-hook with non-UTF-8 argv0");
    assert!(
        out.status.success(),
        "non-UTF-8 executable path must still exit 0, got {:?}",
        out.status.code()
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("[kindling]") && stderr.contains("error:"),
        "expected a Node-format error log on stderr, got {stderr:?}"
    );
}

/// Symlink drop-in: a `kindling-hook` symlink → the umbrella binary behaves as
/// `kindling hook`, taking the type from argv[1]. Lands the observation.
#[test]
fn symlink_kindling_hook_behaves_as_hook() {
    let daemon = Daemon::start();

    // Create a `kindling-hook` symlink next to a temp dir pointing at the real
    // umbrella binary, then invoke it directly so argv[0]'s basename is
    // `kindling-hook`.
    let link_dir = tempfile::tempdir().unwrap();
    let link = link_dir.path().join("kindling-hook");
    symlink_or_copy(Path::new(kindling_bin()), &link);

    let ctx = post_tool_use_ctx();
    // Note: no "hook" arg — the symlink name selects hook mode, argv[1] = type.
    let out = daemon.run_umbrella(link.to_string_lossy().as_ref(), &["post-tool-use"], &ctx);
    assert!(out.status.success(), "symlink hook should exit 0");

    assert_single_command_observation(&daemon);
}

// ---------------------------------------------------------------------------
// (4) Serve surface
// ---------------------------------------------------------------------------

/// `kindling serve` (a CLI verb routed through clap) binds the UDS and
/// idle-shuts-down within a short bound, exiting 0.
#[test]
fn serve_binds_and_idle_shuts_down() {
    let home = tempfile::tempdir().unwrap();
    let socket = home.path().join("k.sock");

    let mut child = ChildGuard::new(
        Command::new(kindling_bin())
            .args([
                "serve",
                "--socket",
                socket.to_string_lossy().as_ref(),
                "--kindling-home",
                home.path().to_string_lossy().as_ref(),
                "--idle-timeout",
                "1",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn kindling serve"),
    );

    let mut bound = false;
    for _ in 0..400 {
        if socket.exists() {
            bound = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(bound, "daemon never bound the socket");

    let status = wait_with_timeout(child.as_mut(), Duration::from_secs(10));
    assert!(status.is_some(), "serve did not idle-shut-down in time");
    assert!(status.unwrap().success(), "serve exited non-zero");
}

/// `kindling serve --daemonize` — the exact invocation `kindling-client` uses
/// when it auto-spawns the daemon on first call — is accepted by clap, binds
/// the socket, and prints nothing to stdout (the banner is suppressed so a
/// caller's stdout, e.g. a hook's JSON, is never corrupted). Regression guard
/// for the bug where the client passed a `--daemonize` flag `serve` did not
/// define, so the spawned daemon exited immediately and cold-spawn failed.
#[test]
fn serve_daemonize_flag_binds_silently() {
    let home = tempfile::tempdir().unwrap();
    let socket = home.path().join("k.sock");

    let child = ChildGuard::new(
        Command::new(kindling_bin())
            .args([
                "serve",
                "--daemonize",
                "--socket",
                socket.to_string_lossy().as_ref(),
                "--kindling-home",
                home.path().to_string_lossy().as_ref(),
                "--idle-timeout",
                "1",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn kindling serve --daemonize"),
    );

    let mut bound = false;
    for _ in 0..400 {
        if socket.exists() {
            bound = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(bound, "daemon never bound the socket under --daemonize");

    let out = child
        .into_child()
        .wait_with_output()
        .expect("wait for daemonized serve");
    assert!(out.status.success(), "daemonized serve exited non-zero");
    assert!(
        out.stdout.is_empty(),
        "--daemonize must suppress the startup banner, got stdout: {:?}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// The actual production cold-spawn path: replicate `kindling-client`'s
/// `Spawner::Command` byte-for-byte — null stdio, own process group, fire and
/// forget (drop the `Child` immediately) — and confirm the daemon survives the
/// detached spawner and binds the socket on its own. The silent-banner test
/// above keeps the child supervised; this one proves detach-and-survive, which
/// is the other half of the original failure mode.
#[cfg(unix)]
#[test]
// Fire-and-forget is the whole point: we replicate the client spawner, which
// drops the `Child` without `wait`. The idle-timeout makes the daemon self-exit
// and the OS reaps it, so no zombie actually lingers.
#[allow(clippy::zombie_processes)]
fn serve_daemonize_detaches_and_survives() {
    use std::os::unix::process::CommandExt;

    let home = tempfile::tempdir().unwrap();
    let socket = home.path().join("k.sock");

    {
        let mut cmd = Command::new(kindling_bin());
        cmd.args([
            "serve",
            "--daemonize",
            "--socket",
            socket.to_string_lossy().as_ref(),
            "--kindling-home",
            home.path().to_string_lossy().as_ref(),
            "--idle-timeout",
            "1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
        // Fire and forget: the returned `Child` is dropped at the end of this
        // block without `wait`, exactly as the client spawner does.
        cmd.spawn()
            .expect("spawn detached kindling serve --daemonize");
    }

    let mut bound = false;
    for _ in 0..400 {
        if socket.exists() {
            bound = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        bound,
        "detached daemon did not survive the dropped spawner to bind the socket"
    );

    // With idle-timeout 1s the orphaned daemon self-exits; the OS reaps the
    // (now-parentless) process. Wait for the socket file to disappear so the
    // test does not leak a lingering daemon into sibling tests.
    for _ in 0..400 {
        if !socket.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// A running in-process daemon on a temp socket with a temp kindling home.
struct Daemon {
    socket_path: PathBuf,
    kindling_home: PathBuf,
    _home: TempDir,
    // Keeps the daemon's runtime alive for the test's lifetime (the server
    // task runs on it); [`Daemon::warm_project`] also drives a request on it.
    runtime: tokio::runtime::Runtime,
    handle: tokio::task::JoinHandle<Result<(), kindling_server::ServerError>>,
}

impl Daemon {
    /// Start a daemon on a dedicated multi-thread runtime owned by the test, so
    /// the (synchronous) `Command` child can talk to it concurrently.
    ///
    /// `REPO_ROOT`'s database is opened before this returns
    /// ([`Self::warm_project`]): a capture hook caps its session-capsule
    /// lookup at 500 ms, and on a loaded CI runner the daemon's first open of
    /// a project can take longer. A hook that raced it would log a lookup
    /// timeout warning that the stderr assertions here do not expect (#631).
    fn start() -> Self {
        let home = tempfile::tempdir().unwrap();
        let home_path = home.path().to_path_buf();
        let socket_path = home_path.join("k.sock");
        let config = kindling_server::ServerConfig {
            socket_path: socket_path.clone(),
            kindling_home: home_path.clone(),
            pid_path: home_path.join("k.pid"),
            port_path: home_path.join("k.port"),
            idle_timeout: Duration::from_secs(3600),
            transport: kindling_server::Transport::default(),
        };
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let handle = runtime.spawn(async move { kindling_server::serve(config).await });
        wait_for_socket(&socket_path);
        let daemon = Self {
            socket_path,
            kindling_home: home_path,
            _home: home,
            runtime,
            handle,
        };
        daemon.warm_project(REPO_ROOT);
        daemon
    }

    /// Make the daemon open `project_root`'s database with one capsule
    /// lookup, as a hook's first request would, with no time limit.
    fn warm_project(&self, project_root: &str) {
        let mut config = kindling_client::ClientConfig::defaults().expect("client config");
        config.socket_path = self.socket_path.clone();
        config.project_root = project_root.to_string();
        config.spawn = kindling_client::Spawner::custom(|| {
            Err(std::io::Error::other("umbrella: never spawn a daemon"))
        });
        self.runtime
            .block_on(kindling_client::Client::with_config(config).get_open_capsule("warm-up"))
            .expect("warm the project database");
    }

    /// Open the project DB the daemon routed to for `REPO_ROOT`.
    fn open_store(&self) -> SqliteKindlingStore {
        let path = project_db_path(&self.kindling_home, REPO_ROOT);
        SqliteKindlingStore::open(&path).expect("open project db")
    }

    /// Run `bin` with `args` and `stdin_json` piped in, with the hook env
    /// (socket override + pinned repo root + TZ) set. Returns the full output.
    fn run_umbrella(
        &self,
        bin: &str,
        args: &[&str],
        stdin_json: impl AsRef<[u8]>,
    ) -> std::process::Output {
        use std::io::Write;
        let mut child = Command::new(bin)
            .args(args)
            // A test HOME, so a hook spool (#346) never lands in the real one.
            .env("HOME", &self.kindling_home)
            .env("KINDLING_SOCK", &self.socket_path)
            .env("KINDLING_REPO_ROOT", REPO_ROOT)
            .env("TZ", "UTC")
            .env_remove("KINDLING_MAX_CONTEXT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn umbrella");
        if let Some(mut stdin) = child.stdin.take() {
            // A hook type that returns early (e.g. an unknown type) may exit
            // before reading stdin; a broken pipe here is not a test failure.
            let _ = stdin.write_all(stdin_json.as_ref());
        }
        wait_with_output_timeout(&mut child, HOOK_TIMEOUT).unwrap_or_else(|| {
            panic!("umbrella hook {bin} {args:?} timed out after {HOOK_TIMEOUT:?}")
        })
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        // Abort the server task; the owned runtime then drops with the struct,
        // winding down any remaining background tasks.
        self.handle.abort();
    }
}

/// The standard post-tool-use hook context used by the hook + symlink tests.
fn post_tool_use_ctx() -> String {
    json!({
        "session_id": SESSION,
        "cwd": REPO_ROOT,
        "tool_name": "Bash",
        "tool_input": { "command": "cargo build --workspace" },
        "tool_result": { "exitCode": 0 },
    })
    .to_string()
}

/// Assert exactly one `command` observation landed for `REPO_ROOT` with the
/// expected content/scope (shared by the hook subcommand + symlink tests).
fn assert_single_command_observation(daemon: &Daemon) {
    let scope = ScopeIds {
        repo_id: Some(REPO_ROOT.to_string()),
        ..Default::default()
    };
    let store = daemon.open_store();
    let obs = store
        .query_observations(Some(&scope), None, None, 50)
        .expect("query observations");
    assert_eq!(obs.len(), 1, "exactly one observation should land");
    let o = &obs[0];
    assert_eq!(o.kind, ObservationKind::Command);
    assert_eq!(o.scope_ids.session_id.as_deref(), Some(SESSION));
    assert_eq!(o.provenance["toolName"], json!("Bash"));
}

fn wait_for_socket(socket_path: &Path) {
    for _ in 0..400 {
        if socket_path.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("daemon socket never appeared: {}", socket_path.display());
}

/// Symlink `target` → `link`. On Unix this MUST produce a real symlink — a
/// fall-back to a hard copy would silently stop testing the symlink drop-in
/// path. On non-Unix (Windows) symlinks need privileges, so fall back to a copy.
fn symlink_or_copy(target: &Path, link: &Path) {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).expect("symlink umbrella binary for drop-in test");
        assert!(
            std::fs::symlink_metadata(link)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false),
            "drop-in link must be a symlink, not a copy: {}",
            link.display()
        );
    }
    #[cfg(not(unix))]
    {
        std::fs::copy(target, link).expect("copy umbrella binary for drop-in test");
    }
}

/// A `Child` that is killed and reaped on drop if it is still running, so an
/// early assertion failure (e.g. socket readiness) cannot leak a live daemon.
struct ChildGuard {
    child: Option<std::process::Child>,
}

impl ChildGuard {
    fn new(child: std::process::Child) -> Self {
        Self { child: Some(child) }
    }

    fn as_mut(&mut self) -> &mut std::process::Child {
        self.child.as_mut().expect("child already taken")
    }

    /// Take ownership of the child, disarming the drop-kill. The caller is now
    /// responsible for waiting on (or reaping) it.
    fn into_child(mut self) -> std::process::Child {
        self.child.take().expect("child already taken")
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            if let Ok(None) = child.try_wait() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

/// Wait for `child` to exit within `timeout`, capturing stdout/stderr. Returns
/// `None` on timeout, after killing the child.
fn wait_with_output_timeout(
    child: &mut std::process::Child,
    timeout: Duration,
) -> Option<std::process::Output> {
    use std::io::Read;
    let start = std::time::Instant::now();
    loop {
        match child.try_wait().expect("try_wait") {
            Some(status) => {
                let mut stdout = Vec::new();
                let mut stderr = Vec::new();
                if let Some(mut p) = child.stdout.take() {
                    p.read_to_end(&mut stdout).expect("read stdout");
                }
                if let Some(mut p) = child.stderr.take() {
                    p.read_to_end(&mut stderr).expect("read stderr");
                }
                return Some(std::process::Output {
                    status,
                    stdout,
                    stderr,
                });
            }
            None => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

/// A deliberately stalled child is killed within the timeout bound rather than
/// stalling the suite.
#[test]
fn wait_with_output_timeout_kills_a_stalled_child() {
    let home = tempfile::tempdir().unwrap();
    let socket = home.path().join("k.sock");
    let mut child = Command::new(kindling_bin())
        .args([
            "serve",
            "--socket",
            socket.to_string_lossy().as_ref(),
            "--kindling-home",
            home.path().to_string_lossy().as_ref(),
            "--idle-timeout",
            "3600",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn stalled serve");

    let start = std::time::Instant::now();
    assert!(
        wait_with_output_timeout(&mut child, Duration::from_secs(2)).is_none(),
        "a serve that never idle-shuts-down should time out"
    );
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "timeout must be bounded, took {:?}",
        start.elapsed()
    );
    assert!(
        child.try_wait().expect("try_wait").is_some(),
        "stalled child should be killed and reaped"
    );
}

/// Wait for a child to exit within `timeout`, returning its status (or `None`
/// on timeout, after killing it).
fn wait_with_timeout(
    child: &mut std::process::Child,
    timeout: Duration,
) -> Option<std::process::ExitStatus> {
    let start = std::time::Instant::now();
    loop {
        match child.try_wait().expect("try_wait") {
            Some(status) => return Some(status),
            None => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}
