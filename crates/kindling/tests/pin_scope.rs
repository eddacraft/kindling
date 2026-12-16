//! `kindling pin` scopes the pin to the project root, so it is injected at that
//! project's session start (GH-338).
//!
//! Session-start injection selects pins by `{ repoId: <project root> }`, with
//! the root resolved by the hooks as `KINDLING_REPO_ROOT` (when cwd is inside
//! it), else the Git toplevel, else cwd. These tests run the real binary under
//! a temp `HOME` with two Git repositories and assert that a CLI pin carries
//! its project's root, is injected there, and is not injected for the other
//! project, both over the daemon and embedded with an explicit `--db` (the
//! shape the Claude Code plugin's `/kindling:memory-pin` uses).

mod support;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use kindling_service::KindlingService;
use kindling_types::ScopeIds;
use serde_json::{json, Value};
use support::{assert_success, json_stdout, stdout};
use tempfile::TempDir;

/// A temp `HOME` plus two Git repositories, `alpha` and `beta`.
struct Workspace {
    _dir: TempDir,
    home: PathBuf,
    alpha: PathBuf,
    beta: PathBuf,
}

impl Workspace {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let home = base.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let alpha = git_init(&base.join("alpha"));
        let beta = git_init(&base.join("beta"));
        Self {
            _dir: dir,
            home,
            alpha,
            beta,
        }
    }

    fn kindling_home(&self) -> PathBuf {
        self.home.join(".kindling")
    }

    /// The CLI in `cwd` with a clean routing environment under the temp `HOME`.
    fn command(&self, cwd: &Path, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_kindling"));
        cmd.args(args)
            .current_dir(cwd)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("TZ", "UTC")
            .env_remove("KINDLING_DB_PATH")
            .env_remove("KINDLING_REPO_ROOT")
            .env_remove("KINDLING_SOCK")
            .env_remove("KINDLING_MAX_CONTEXT")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE");
        cmd
    }

    fn run(&self, cwd: &Path, args: &[&str]) -> Output {
        self.command(cwd, args).output().expect("run kindling")
    }

    fn run_with_env(&self, cwd: &Path, args: &[&str], envs: &[(&str, &Path)]) -> Output {
        let mut cmd = self.command(cwd, args);
        for (key, value) in envs {
            cmd.env(key, value);
        }
        cmd.output().expect("run kindling")
    }

    /// `kindling hook session-start` for `project`, returning the injected
    /// `additionalContext` (empty when nothing is injected).
    fn session_start_context(&self, project: &Path, session_id: &str) -> String {
        self.hook_context("session-start", project, session_id, &[])
    }

    /// Run `kindling hook <hook>` with cwd and payload `cwd` set to `project`,
    /// returning the injected `additionalContext` (empty when nothing is
    /// injected).
    fn hook_context(
        &self,
        hook: &str,
        project: &Path,
        session_id: &str,
        envs: &[(&str, &Path)],
    ) -> String {
        self.hook_context_with_source(hook, project, session_id, envs, "startup")
    }

    /// [`Self::hook_context`] with an explicit SessionStart `source`
    /// (`startup`, `compact`, `resume`, ...).
    fn hook_context_with_source(
        &self,
        hook: &str,
        project: &Path,
        session_id: &str,
        envs: &[(&str, &Path)],
        source: &str,
    ) -> String {
        let mut cmd = self.command(project, &["hook", hook]);
        for (key, value) in envs {
            cmd.env(key, value);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn hook");
        let payload = json!({
            "session_id": session_id,
            "cwd": project,
            "source": source,
        });
        child
            .stdin
            .take()
            .expect("hook stdin")
            .write_all(payload.to_string().as_bytes())
            .expect("write hook stdin");
        let out = child.wait_with_output().expect("await hook");
        assert_success(&out);
        let text = stdout(&out);
        if text.trim().is_empty() {
            return String::new();
        }
        let v: Value = serde_json::from_str(&text).expect("hook stdout is JSON");
        v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }
}

/// `git init` at `path` and return the root Git reports for it.
fn git_init(path: &Path) -> PathBuf {
    std::fs::create_dir_all(path).unwrap();
    let out = Command::new("git")
        .args(["init", "-q"])
        .current_dir(path)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .expect("git is installed");
    assert!(out.status.success(), "git init failed");
    let out = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(path)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .expect("git is installed");
    assert!(out.status.success());
    // Strip only Git's trailing newline: the path itself may end in spaces.
    let root = String::from_utf8(out.stdout).unwrap();
    PathBuf::from(root.strip_suffix('\n').unwrap_or(&root))
}

fn root_str(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn repo_scope(root: &Path) -> ScopeIds {
    ScopeIds {
        repo_id: Some(root_str(root)),
        ..Default::default()
    }
}

/// Notes of the pins session-start injection would include for `root`.
fn injected_pin_notes(service: &KindlingService, root: &Path) -> Vec<String> {
    let mut notes: Vec<String> = service
        .session_start_context(&repo_scope(root), 10)
        .expect("session-start context")
        .pins
        .into_iter()
        .map(|p| p.note.unwrap_or_default())
        .collect();
    notes.sort();
    notes
}

/// Start an in-process daemon on the workspace's default socket (what both the
/// CLI and the hooks resolve from the temp `HOME`).
#[cfg(unix)]
async fn start_daemon(
    ws: &Workspace,
) -> tokio::task::JoinHandle<Result<(), kindling_server::ServerError>> {
    use std::time::Duration;

    let kindling_home = ws.kindling_home();
    std::fs::create_dir_all(&kindling_home).unwrap();
    let socket = kindling_home.join("kindling.sock");
    let config = kindling_server::ServerConfig {
        socket_path: socket.clone(),
        kindling_home: kindling_home.clone(),
        pid_path: kindling_home.join("kindling.pid"),
        port_path: kindling_home.join("kindling.port"),
        idle_timeout: Duration::from_secs(3600),
        transport: kindling_server::Transport::default(),
    };
    let handle = tokio::spawn(async move { kindling_server::serve(config).await });
    for _ in 0..400 {
        if socket.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(socket.exists(), "daemon socket never appeared");
    handle
}

/// Over the daemon: a pin made in `alpha` carries alpha's root, appears in
/// alpha's session-start injection, and not in beta's.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn via_daemon_pin_is_injected_for_its_project_only() {
    let ws = Workspace::new();
    let daemon = start_daemon(&ws).await;

    let ws = std::sync::Arc::new(ws);
    let (pin, alpha_ctx, beta_ctx) = tokio::task::spawn_blocking({
        let ws = ws.clone();
        move || {
            // Something to pin in each project, so beta's injection is not
            // empty merely because beta has no memory at all.
            let log = ws.run(
                &ws.alpha,
                &["--via-daemon", "log", "alpha decision", "--json"],
            );
            assert_success(&log);
            assert_success(&ws.run(&ws.beta, &["--via-daemon", "log", "beta work"]));
            let obs_id = json_stdout(&log)["id"].as_str().unwrap().to_string();

            let pin = ws.run(
                &ws.alpha,
                &[
                    "--via-daemon",
                    "pin",
                    "observation",
                    &obs_id,
                    "--note",
                    "keep the alpha decision",
                    "--json",
                ],
            );
            let alpha_ctx = ws.session_start_context(&ws.alpha, "alpha-next");
            let beta_ctx = ws.session_start_context(&ws.beta, "beta-next");
            (pin, alpha_ctx, beta_ctx)
        }
    })
    .await
    .unwrap();
    daemon.abort();
    let _ = daemon.await;

    assert_success(&pin);
    let pinned = json_stdout(&pin);
    assert_eq!(pinned["scopeIds"]["repoId"], json!(root_str(&ws.alpha)));

    assert!(
        alpha_ctx.contains("## Pinned Items") && alpha_ctx.contains("keep the alpha decision"),
        "alpha's session start should inject the pin, got: {alpha_ctx:?}"
    );
    assert!(
        beta_ctx.contains("beta work"),
        "beta's session start should inject beta's own memory, got: {beta_ctx:?}"
    );
    assert!(
        !beta_ctx.contains("Pinned Items") && !beta_ctx.contains("keep the alpha decision"),
        "beta's session start must not inject alpha's pin, got: {beta_ctx:?}"
    );
}

/// Embedded with a shared `--db` (the plugin's shape): the pin is scoped to the
/// project the command runs in, `--repo` overrides that, and summary pins are
/// scoped the same way.
#[test]
fn embedded_pin_with_explicit_db_is_scoped_to_the_project() {
    let ws = Workspace::new();
    let db = ws.home.join("shared.db");
    let db = db.to_str().unwrap();

    let log = ws.run(&ws.alpha, &["log", "alpha decision", "--db", db, "--json"]);
    assert_success(&log);
    let obs_id = json_stdout(&log)["id"].as_str().unwrap().to_string();

    let pin = ws.run(
        &ws.alpha,
        &[
            "pin",
            "observation",
            &obs_id,
            "--note",
            "default scope",
            "--db",
            db,
            "--json",
        ],
    );
    assert_success(&pin);
    assert_eq!(
        json_stdout(&pin)["scopeIds"]["repoId"],
        json!(root_str(&ws.alpha))
    );

    let explicit = ws.run(
        &ws.alpha,
        &[
            "pin",
            "observation",
            &obs_id,
            "--note",
            "explicit repo",
            "--repo",
            &root_str(&ws.beta),
            "--db",
            db,
            "--json",
        ],
    );
    assert_success(&explicit);
    assert_eq!(
        json_stdout(&explicit)["scopeIds"]["repoId"],
        json!(root_str(&ws.beta))
    );

    // A summary pin, from a subdirectory of alpha: still alpha's root.
    let open = ws.run(
        &ws.alpha,
        &["capsule", "open", "--intent", "work", "--db", db, "--json"],
    );
    assert_success(&open);
    let capsule_id = json_stdout(&open)["id"].as_str().unwrap().to_string();
    assert_success(&ws.run(
        &ws.alpha,
        &[
            "capsule",
            "close",
            &capsule_id,
            "--summary",
            "done",
            "--db",
            db,
        ],
    ));
    let summary_id = KindlingService::open(Path::new(db))
        .unwrap()
        .get_latest_summary(&capsule_id)
        .unwrap()
        .expect("summary")
        .id;
    let subdir = ws.alpha.join("src");
    std::fs::create_dir_all(&subdir).unwrap();
    let summary_pin = ws.run(
        &subdir,
        &[
            "pin",
            "summary",
            &summary_id,
            "--note",
            "summary pin",
            "--db",
            db,
            "--json",
        ],
    );
    assert_success(&summary_pin);
    assert_eq!(
        json_stdout(&summary_pin)["scopeIds"]["repoId"],
        json!(root_str(&ws.alpha))
    );

    let service = KindlingService::open(Path::new(db)).unwrap();
    assert_eq!(
        injected_pin_notes(&service, &ws.alpha),
        vec!["default scope".to_string(), "summary pin".to_string()]
    );
    assert_eq!(
        injected_pin_notes(&service, &ws.beta),
        vec!["explicit repo".to_string()]
    );
}

/// Make the workspace daemon open `root`'s routed database with one untimed
/// capsule lookup, as a hook's first request would. SessionStart caps each
/// request at 3 s, and a fresh daemon opens a project's database on its first
/// request, so an unwarmed hook could race that open on a loaded runner (#631).
#[cfg(unix)]
async fn warm_project(ws: &Workspace, root: &Path) {
    let mut config = kindling_client::ClientConfig::defaults().expect("client config");
    config.socket_path = ws.kindling_home().join("kindling.sock");
    config.project_root = root_str(root);
    config.spawn = kindling_client::Spawner::custom(|| {
        Err(std::io::Error::other("pin_scope: never spawn a daemon"))
    });
    kindling_client::Client::with_config(config)
        .get_open_capsule("warm-up")
        .await
        .expect("warm the project database");
}

/// Embedded with `--db` set to each project's routed database (the plugin's
/// `/kindling:memory-pin` shape), with a daemon serving the hooks: the real
/// SessionStart hook injects the pin in its own project and not in the other.
///
/// With `daemon_opened_first`, the daemon already holds both databases open
/// when the embedded CLI writes, so the hook must see a write made by another
/// process rather than a stale view.
#[cfg(unix)]
async fn embedded_pin_reaches_session_start(daemon_opened_first: bool) {
    let ws = Workspace::new();
    let daemon = start_daemon(&ws).await;
    let ws = std::sync::Arc::new(ws);
    if daemon_opened_first {
        warm_project(&ws, &ws.alpha).await;
        warm_project(&ws, &ws.beta).await;
        // Serve alpha's session-start context once before the write, so any
        // view the daemon could keep from that request already exists.
        let before = tokio::task::spawn_blocking({
            let ws = ws.clone();
            move || ws.session_start_context(&ws.alpha, "alpha-before")
        })
        .await
        .unwrap();
        assert!(
            !before.contains("keep the embedded decision"),
            "no pin exists before the embedded write, got: {before:?}"
        );
    }

    let alpha_db = kindling_store::project_db_path(&ws.kindling_home(), &root_str(&ws.alpha));
    let beta_db = kindling_store::project_db_path(&ws.kindling_home(), &root_str(&ws.beta));
    let (pin, beta_log) = tokio::task::spawn_blocking({
        let ws = ws.clone();
        let (alpha_db, beta_db) = (alpha_db.clone(), beta_db.clone());
        move || {
            let alpha_db = alpha_db.to_str().unwrap();
            let beta_db = beta_db.to_str().unwrap();
            let log = ws.run(
                &ws.alpha,
                &["log", "alpha decision", "--db", alpha_db, "--json"],
            );
            assert_success(&log);
            let obs_id = json_stdout(&log)["id"].as_str().unwrap().to_string();
            let pin = ws.run(
                &ws.alpha,
                &[
                    "pin",
                    "observation",
                    &obs_id,
                    "--note",
                    "keep the embedded decision",
                    "--db",
                    alpha_db,
                    "--json",
                ],
            );
            // Something in beta too, so beta's injection is not empty merely
            // because beta has no memory at all.
            let beta_log = ws.run(&ws.beta, &["log", "beta work", "--db", beta_db]);
            (pin, beta_log)
        }
    })
    .await
    .unwrap();
    assert_success(&pin);
    assert_success(&beta_log);
    assert_eq!(
        json_stdout(&pin)["scopeIds"]["repoId"],
        json!(root_str(&ws.alpha))
    );

    if !daemon_opened_first {
        warm_project(&ws, &ws.alpha).await;
        warm_project(&ws, &ws.beta).await;
    }
    let (alpha_ctx, beta_ctx) = tokio::task::spawn_blocking({
        let ws = ws.clone();
        move || {
            (
                ws.session_start_context(&ws.alpha, "alpha-next"),
                ws.session_start_context(&ws.beta, "beta-next"),
            )
        }
    })
    .await
    .unwrap();
    daemon.abort();
    let _ = daemon.await;

    assert!(
        alpha_ctx.contains("## Pinned Items") && alpha_ctx.contains("keep the embedded decision"),
        "alpha's session start should inject the embedded pin, got: {alpha_ctx:?}"
    );
    assert!(
        beta_ctx.contains("beta work"),
        "beta's session start should inject beta's own memory, got: {beta_ctx:?}"
    );
    assert!(
        !beta_ctx.contains("Pinned Items") && !beta_ctx.contains("keep the embedded decision"),
        "beta's session start must not inject alpha's pin, got: {beta_ctx:?}"
    );
}

/// The embedded CLI creates each project's routed database before the daemon
/// opens it.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn embedded_pin_in_the_routed_db_is_injected_by_session_start() {
    embedded_pin_reaches_session_start(false).await;
}

/// The daemon already holds each project's database open when the embedded
/// CLI writes the pin.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn embedded_pin_written_while_the_daemon_holds_the_db_is_injected() {
    embedded_pin_reaches_session_start(true).await;
}

/// Over the daemon from a subdirectory: the pin is scoped to the repository
/// root, not the subdirectory, so the root's session start injects it.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn via_daemon_pin_from_a_subdir_is_injected_at_the_repo_root() {
    let ws = Workspace::new();
    let daemon = start_daemon(&ws).await;
    let nested = ws.alpha.join("src").join("deep");
    std::fs::create_dir_all(&nested).unwrap();

    let ws = std::sync::Arc::new(ws);
    let (pin, ctx) = tokio::task::spawn_blocking({
        let ws = ws.clone();
        move || {
            let log = ws.run(&nested, &["--via-daemon", "log", "deep work", "--json"]);
            assert_success(&log);
            let obs_id = json_stdout(&log)["id"].as_str().unwrap().to_string();
            let pin = ws.run(
                &nested,
                &[
                    "--via-daemon",
                    "pin",
                    "observation",
                    &obs_id,
                    "--note",
                    "pinned from a subdir",
                    "--json",
                ],
            );
            let ctx = ws.session_start_context(&ws.alpha, "alpha-next");
            (pin, ctx)
        }
    })
    .await
    .unwrap();
    daemon.abort();
    let _ = daemon.await;

    assert_success(&pin);
    assert_eq!(
        json_stdout(&pin)["scopeIds"]["repoId"],
        json!(root_str(&ws.alpha))
    );
    assert!(
        ctx.contains("## Pinned Items") && ctx.contains("pinned from a subdir"),
        "the repo root's session start should inject the pin, got: {ctx:?}"
    );
}

/// `KINDLING_REPO_ROOT` decides the project root when the command runs inside
/// it, exactly as it does for the hooks, so the pin's `repoId` is the override
/// value session-start queries with.
#[test]
fn embedded_pin_honours_kindling_repo_root_from_a_subdir() {
    let ws = Workspace::new();
    // A non-Git tree, so the override (not Git) decides the root.
    let outer = ws.home.join("outer");
    let inner = outer.join("inner");
    std::fs::create_dir_all(&inner).unwrap();
    let db = ws.home.join("shared.db");
    let db = db.to_str().unwrap();
    let envs: &[(&str, &Path)] = &[("KINDLING_REPO_ROOT", &outer)];

    let log = ws.run_with_env(&inner, &["log", "override", "--db", db, "--json"], envs);
    assert_success(&log);
    let obs_id = json_stdout(&log)["id"].as_str().unwrap().to_string();
    let pin = ws.run_with_env(
        &inner,
        &[
            "pin",
            "observation",
            &obs_id,
            "--note",
            "override root",
            "--db",
            db,
            "--json",
        ],
        envs,
    );
    assert_success(&pin);
    assert_eq!(
        json_stdout(&pin)["scopeIds"]["repoId"],
        json!(root_str(&outer))
    );

    let service = KindlingService::open(Path::new(db)).unwrap();
    assert_eq!(
        injected_pin_notes(&service, &outer),
        vec!["override root".to_string()]
    );
    assert!(injected_pin_notes(&service, &inner).is_empty());
}

/// `kindling log` then `kindling pin observation` embedded against `db`, both
/// run in `cwd` with `envs`; returns the pin output.
fn embedded_log_and_pin(
    ws: &Workspace,
    cwd: &Path,
    db: &str,
    note: &str,
    envs: &[(&str, &Path)],
) -> Output {
    let log = ws.run_with_env(cwd, &["log", note, "--db", db, "--json"], envs);
    assert_success(&log);
    let obs_id = json_stdout(&log)["id"].as_str().unwrap().to_string();
    ws.run_with_env(
        cwd,
        &[
            "pin",
            "observation",
            &obs_id,
            "--note",
            note,
            "--db",
            db,
            "--json",
        ],
        envs,
    )
}

/// Inside a Git repository, a `KINDLING_REPO_ROOT` that contains cwd beats the
/// Git toplevel: the pin is scoped to the override, injected there, and not at
/// the repository root.
#[test]
fn embedded_pin_override_wins_over_a_conflicting_git_root() {
    let ws = Workspace::new();
    let sub = ws.alpha.join("sub");
    let deep = sub.join("deep");
    std::fs::create_dir_all(&deep).unwrap();
    let db = ws.home.join("shared.db");
    let db = db.to_str().unwrap();

    let pin = embedded_log_and_pin(
        &ws,
        &deep,
        db,
        "override over git",
        &[("KINDLING_REPO_ROOT", &sub)],
    );
    assert_success(&pin);
    assert_eq!(
        json_stdout(&pin)["scopeIds"]["repoId"],
        json!(root_str(&sub))
    );

    let service = KindlingService::open(Path::new(db)).unwrap();
    assert_eq!(
        injected_pin_notes(&service, &sub),
        vec!["override over git".to_string()]
    );
    assert!(
        injected_pin_notes(&service, &ws.alpha).is_empty(),
        "the Git root must not receive a pin scoped to the override"
    );
}

/// A `KINDLING_REPO_ROOT` that does not contain cwd is ignored: the pin falls
/// back to the Git root of cwd's repository, not the override.
#[test]
fn embedded_pin_override_outside_cwd_falls_back_to_the_git_root() {
    let ws = Workspace::new();
    let sub = ws.alpha.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let db = ws.home.join("shared.db");
    let db = db.to_str().unwrap();

    let pin = embedded_log_and_pin(
        &ws,
        &sub,
        db,
        "out-of-root override",
        &[("KINDLING_REPO_ROOT", &ws.beta)],
    );
    assert_success(&pin);
    assert_eq!(
        json_stdout(&pin)["scopeIds"]["repoId"],
        json!(root_str(&ws.alpha))
    );

    let service = KindlingService::open(Path::new(db)).unwrap();
    assert_eq!(
        injected_pin_notes(&service, &ws.alpha),
        vec!["out-of-root override".to_string()]
    );
    assert!(
        injected_pin_notes(&service, &ws.beta).is_empty(),
        "an override that does not contain cwd must not scope the pin"
    );
}

/// Outside any Git repository, the project root falls back to the working
/// directory, as it does for the hooks.
#[test]
fn embedded_pin_outside_git_is_scoped_to_the_cwd() {
    let ws = Workspace::new();
    let plain = ws.home.join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let db = ws.home.join("shared.db");
    let db = db.to_str().unwrap();

    let log = ws.run(&plain, &["log", "plain dir", "--db", db, "--json"]);
    assert_success(&log);
    let obs_id = json_stdout(&log)["id"].as_str().unwrap().to_string();
    let pin = ws.run(
        &plain,
        &[
            "pin",
            "observation",
            &obs_id,
            "--note",
            "cwd root",
            "--db",
            db,
            "--json",
        ],
    );
    assert_success(&pin);
    assert_eq!(
        json_stdout(&pin)["scopeIds"]["repoId"],
        json!(root_str(&plain))
    );

    let service = KindlingService::open(Path::new(db)).unwrap();
    assert_eq!(
        injected_pin_notes(&service, &plain),
        vec!["cwd root".to_string()]
    );
}

/// An empty `--repo` is rejected rather than stored as a scope no project
/// root can match.
#[test]
fn empty_repo_is_rejected() {
    let ws = Workspace::new();
    let db = ws.home.join("shared.db");
    let db = db.to_str().unwrap();

    let out = ws.run(
        &ws.alpha,
        &["pin", "observation", "obs_x", "--repo", "", "--db", db],
    );
    assert!(!out.status.success(), "empty --repo must be rejected");
    assert!(
        support::stderr(&out).contains("--repo"),
        "error should name the flag, got: {}",
        support::stderr(&out)
    );
    assert!(
        !Path::new(db).exists(),
        "argument errors must not open the database"
    );
}

/// `list pins` filters on the stored scope: unscoped lists every pin, and
/// `--repo` lists only the pins scoped to that repository.
#[test]
fn list_pins_filters_by_the_pin_scope() {
    let ws = Workspace::new();
    let db = ws.home.join("shared.db");
    let db = db.to_str().unwrap();

    let log = ws.run(&ws.alpha, &["log", "shared", "--db", db, "--json"]);
    assert_success(&log);
    let obs_id = json_stdout(&log)["id"].as_str().unwrap().to_string();
    for (cwd, note) in [(&ws.alpha, "alpha pin"), (&ws.beta, "beta pin")] {
        assert_success(&ws.run(
            cwd,
            &["pin", "observation", &obs_id, "--note", note, "--db", db],
        ));
    }

    let notes = |extra: &[&str]| -> Vec<String> {
        let mut args = vec!["list", "pins", "--db", db, "--json"];
        args.extend_from_slice(extra);
        let out = ws.run(&ws.alpha, &args);
        assert_success(&out);
        let mut notes: Vec<String> = json_stdout(&out)
            .as_array()
            .expect("pins array")
            .iter()
            .map(|p| p["reason"].as_str().unwrap_or_default().to_string())
            .collect();
        notes.sort();
        notes
    };
    let alpha = root_str(&ws.alpha);
    let beta = root_str(&ws.beta);

    assert_eq!(notes(&[]), vec!["alpha pin", "beta pin"]);
    assert_eq!(notes(&["--repo", &alpha]), vec!["alpha pin"]);
    assert_eq!(notes(&["--repo", &beta]), vec!["beta pin"]);
}

/// The post-compaction context (SessionStart with `source: "compact"`, one
/// block that lists each pin once) selects pins by the same project scope, so a
/// CLI pin is preserved across compaction in its project and not in another.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn via_daemon_pin_is_in_post_compaction_context_for_its_project_only() {
    let ws = Workspace::new();
    let daemon = start_daemon(&ws).await;

    let ws = std::sync::Arc::new(ws);
    let (pin, alpha_ctx, beta_ctx) = tokio::task::spawn_blocking({
        let ws = ws.clone();
        move || {
            let log = ws.run(
                &ws.alpha,
                &["--via-daemon", "log", "alpha decision", "--json"],
            );
            assert_success(&log);
            // Something in beta too, so beta's compact context is not empty
            // merely because beta has no memory at all.
            assert_success(&ws.run(&ws.beta, &["--via-daemon", "log", "beta work"]));
            let obs_id = json_stdout(&log)["id"].as_str().unwrap().to_string();
            let pin = ws.run(
                &ws.alpha,
                &[
                    "--via-daemon",
                    "pin",
                    "observation",
                    &obs_id,
                    "--note",
                    "survive compaction",
                ],
            );
            let alpha_ctx =
                ws.hook_context_with_source("session-start", &ws.alpha, "alpha-s", &[], "compact");
            let beta_ctx =
                ws.hook_context_with_source("session-start", &ws.beta, "beta-s", &[], "compact");
            (pin, alpha_ctx, beta_ctx)
        }
    })
    .await
    .unwrap();
    daemon.abort();
    let _ = daemon.await;

    assert_success(&pin);
    assert_eq!(
        alpha_ctx
            .matches("## Pinned Items\n- **survive compaction**: alpha decision\n")
            .count(),
        1,
        "alpha's post-compaction context should list the pin once, got: {alpha_ctx:?}"
    );
    assert!(
        beta_ctx.contains("beta work"),
        "beta's post-compaction context should include beta's own memory, got: {beta_ctx:?}"
    );
    assert!(
        !beta_ctx.contains("survive compaction"),
        "beta's post-compaction context must not include alpha's pin, got: {beta_ctx:?}"
    );
}

/// Over the daemon with `KINDLING_REPO_ROOT`: the pin is scoped to the
/// override root, and the hooks, given the same override, inject it.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn via_daemon_pin_honours_kindling_repo_root() {
    let ws = Workspace::new();
    let daemon = start_daemon(&ws).await;
    // A non-Git tree, so the override (not Git) decides the root.
    let outer = ws.home.join("outer");
    let inner = outer.join("inner");
    std::fs::create_dir_all(&inner).unwrap();

    let ws = std::sync::Arc::new(ws);
    let (pin, ctx) = tokio::task::spawn_blocking({
        let ws = ws.clone();
        let (outer, inner) = (outer.clone(), inner.clone());
        move || {
            let envs: &[(&str, &Path)] = &[("KINDLING_REPO_ROOT", &outer)];
            let log = ws.run_with_env(&inner, &["--via-daemon", "log", "override", "--json"], envs);
            assert_success(&log);
            let obs_id = json_stdout(&log)["id"].as_str().unwrap().to_string();
            let pin = ws.run_with_env(
                &inner,
                &[
                    "--via-daemon",
                    "pin",
                    "observation",
                    &obs_id,
                    "--note",
                    "override root",
                    "--json",
                ],
                envs,
            );
            let ctx = ws.hook_context("session-start", &inner, "next", envs);
            (pin, ctx)
        }
    })
    .await
    .unwrap();
    daemon.abort();
    let _ = daemon.await;

    assert_success(&pin);
    assert_eq!(
        json_stdout(&pin)["scopeIds"]["repoId"],
        json!(root_str(&outer))
    );
    assert!(
        ctx.contains("## Pinned Items") && ctx.contains("override root"),
        "session start under the override should inject the pin, got: {ctx:?}"
    );
}

/// Over the daemon, inside a Git repository: a `KINDLING_REPO_ROOT` that
/// contains cwd beats the Git toplevel, so the pin is scoped to the override,
/// session start under the override injects it, and session start at the
/// repository root without the override does not.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn via_daemon_pin_override_wins_over_a_conflicting_git_root() {
    let ws = Workspace::new();
    let daemon = start_daemon(&ws).await;
    let sub = ws.alpha.join("sub");
    let deep = sub.join("deep");
    std::fs::create_dir_all(&deep).unwrap();

    let ws = std::sync::Arc::new(ws);
    let (pin, override_ctx, git_root_ctx) = tokio::task::spawn_blocking({
        let ws = ws.clone();
        let (sub, deep) = (sub.clone(), deep.clone());
        move || {
            let envs: &[(&str, &Path)] = &[("KINDLING_REPO_ROOT", &sub)];
            let log = ws.run_with_env(
                &deep,
                &["--via-daemon", "log", "override over git", "--json"],
                envs,
            );
            assert_success(&log);
            let obs_id = json_stdout(&log)["id"].as_str().unwrap().to_string();
            let pin = ws.run_with_env(
                &deep,
                &[
                    "--via-daemon",
                    "pin",
                    "observation",
                    &obs_id,
                    "--note",
                    "override over git",
                    "--json",
                ],
                envs,
            );
            let override_ctx = ws.hook_context("session-start", &deep, "next", envs);
            let git_root_ctx = ws.session_start_context(&ws.alpha, "alpha-next");
            (pin, override_ctx, git_root_ctx)
        }
    })
    .await
    .unwrap();
    daemon.abort();
    let _ = daemon.await;

    assert_success(&pin);
    assert_eq!(
        json_stdout(&pin)["scopeIds"]["repoId"],
        json!(root_str(&sub))
    );
    assert!(
        override_ctx.contains("## Pinned Items") && override_ctx.contains("override over git"),
        "session start under the override should inject the pin, got: {override_ctx:?}"
    );
    assert!(
        !git_root_ctx.contains("override over git"),
        "the Git root's session start must not inject the override's pin, got: {git_root_ctx:?}"
    );
}

/// A whitespace-only `--repo` is rejected like an empty one.
#[test]
fn whitespace_repo_is_rejected() {
    let ws = Workspace::new();
    let db = ws.home.join("shared.db");
    let db = db.to_str().unwrap();

    let out = ws.run(
        &ws.alpha,
        &["pin", "observation", "obs_x", "--repo", "  ", "--db", db],
    );
    assert!(!out.status.success(), "whitespace --repo must be rejected");
    assert!(
        support::stderr(&out).contains("--repo"),
        "error should name the flag, got: {}",
        support::stderr(&out)
    );
    assert!(
        !Path::new(db).exists(),
        "argument errors must not open the database"
    );
}

/// A project root containing spaces is stored exactly as Git reports it, so
/// it still equals the root the hooks send.
#[test]
fn embedded_pin_keeps_a_spaced_project_root_verbatim() {
    let ws = Workspace::new();
    let spaced = git_init(&ws.home.join(" my project "));
    assert!(root_str(&spaced).contains(" my project "));
    let db = ws.home.join("shared.db");
    let db = db.to_str().unwrap();

    let log = ws.run(&spaced, &["log", "spaced", "--db", db, "--json"]);
    assert_success(&log);
    let obs_id = json_stdout(&log)["id"].as_str().unwrap().to_string();
    let pin = ws.run(
        &spaced,
        &["pin", "observation", &obs_id, "--db", db, "--json"],
    );
    assert_success(&pin);
    assert_eq!(
        json_stdout(&pin)["scopeIds"]["repoId"],
        json!(root_str(&spaced))
    );
}

/// An explicit `--repo` with interior, leading or trailing spaces is stored
/// as typed, not trimmed or rejected.
#[test]
fn explicit_repo_with_spaces_is_stored_verbatim() {
    let ws = Workspace::new();
    let db = ws.home.join("shared.db");
    let db = db.to_str().unwrap();

    let log = ws.run(&ws.alpha, &["log", "spaced", "--db", db, "--json"]);
    assert_success(&log);
    let obs_id = json_stdout(&log)["id"].as_str().unwrap().to_string();

    for repo in ["a b", " a", "a ", " a b "] {
        let pin = ws.run(
            &ws.alpha,
            &[
                "pin",
                "observation",
                &obs_id,
                "--repo",
                repo,
                "--db",
                db,
                "--json",
            ],
        );
        assert_success(&pin);
        assert_eq!(
            json_stdout(&pin)["scopeIds"]["repoId"],
            json!(repo),
            "--repo {repo:?} must be stored verbatim"
        );

        let list = ws.run(
            &ws.alpha,
            &["list", "pins", "--repo", repo, "--db", db, "--json"],
        );
        assert_success(&list);
        assert_eq!(
            json_stdout(&list).as_array().expect("pins array").len(),
            1,
            "exactly one pin is scoped to {repo:?}"
        );
    }
}
