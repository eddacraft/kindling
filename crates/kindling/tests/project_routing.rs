//! Project routing parity between the CLI and the hooks (GH-205).
//!
//! The hooks resolve the project root as `KINDLING_REPO_ROOT` (when cwd is
//! inside it), else the Git toplevel, else cwd, and hash that into
//! `<kindling home>/projects/<hash>/kindling.db`. These tests run the real
//! binary with no `--db` under a temp `HOME` and assert the CLI — embedded and
//! `--via-daemon` — resolves the same database from a repository root and from
//! a nested subdirectory.

mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use support::{assert_success, json_stdout, stdout};
use tempfile::TempDir;

/// A temp `HOME` plus a Git repository with a nested subdirectory.
struct Workspace {
    _dir: TempDir,
    home: PathBuf,
    repo: PathBuf,
    nested: PathBuf,
}

impl Workspace {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let home = base.join("home");
        let repo = base.join("repo");
        let nested = repo.join("src").join("deep");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&nested).unwrap();
        let out = git(&repo).args(["init", "-q"]).output().expect("git");
        assert!(out.status.success(), "git init failed");
        Self {
            _dir: dir,
            home,
            repo,
            nested,
        }
    }

    /// The kindling home the CLI derives from `HOME`.
    fn kindling_home(&self) -> PathBuf {
        self.home.join(".kindling")
    }

    /// What the hooks hash for this repository: Git's raw toplevel output minus
    /// its single line terminator.
    fn git_root(&self) -> String {
        let out = git(&self.nested)
            .args(["rev-parse", "--show-toplevel"])
            .output()
            .expect("git");
        assert!(out.status.success());
        let s = String::from_utf8(out.stdout).unwrap();
        if cfg!(windows) {
            s.strip_suffix("\r\n")
                .or_else(|| s.strip_suffix('\n'))
                .unwrap_or(&s)
                .to_string()
        } else {
            s.strip_suffix('\n').unwrap_or(&s).to_string()
        }
    }

    fn db_for_root(&self, root: &str) -> PathBuf {
        kindling_store::project_db_path(&self.kindling_home(), root)
    }

    /// Run the CLI in `cwd` with no `--db` and a clean routing environment.
    fn run(&self, cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_kindling"));
        cmd.args(args)
            .current_dir(cwd)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env_remove("KINDLING_DB_PATH")
            .env_remove("KINDLING_REPO_ROOT")
            .env_remove("KINDLING_SOCK")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE");
        for (key, value) in envs {
            cmd.env(key, value);
        }
        cmd.output().expect("run kindling")
    }

    /// `status --json` in `cwd`, returning the database path it resolved.
    fn status_db(&self, cwd: &Path, envs: &[(&str, &str)]) -> PathBuf {
        let out = self.run(cwd, &["status", "--json"], envs);
        assert_success(&out);
        let v = json_stdout(&out);
        PathBuf::from(v["database"]["path"].as_str().expect("database.path"))
    }
}

fn git(cwd: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE");
    cmd
}

#[test]
fn embedded_root_and_subdir_resolve_the_hook_project_db() {
    let ws = Workspace::new();
    let expected = ws.db_for_root(&ws.git_root());

    assert_eq!(ws.status_db(&ws.repo, &[]), expected);
    assert_eq!(ws.status_db(&ws.nested, &[]), expected);
}

#[test]
fn embedded_root_and_subdir_see_the_same_data() {
    let ws = Workspace::new();

    assert_success(&ws.run(&ws.repo, &["log", "written at the root"], &[]));
    assert_success(&ws.run(&ws.nested, &["log", "written in a subdir"], &[]));

    for cwd in [&ws.repo, &ws.nested] {
        let out = ws.run(cwd, &["search", "written", "--json"], &[]);
        assert_success(&out);
        let text = stdout(&out);
        assert!(
            text.contains("written at the root") && text.contains("written in a subdir"),
            "search from {cwd:?} should see both writes, got: {text}"
        );
    }

    // No database was created for the subdirectory's own hash.
    let nested_db = ws.db_for_root(&ws.nested.to_string_lossy());
    assert!(!nested_db.exists(), "subdir DB was created: {nested_db:?}");
}

#[test]
fn kindling_db_path_still_wins_from_a_subdir() {
    let ws = Workspace::new();
    let explicit = ws.home.join("explicit.db");
    let explicit_str = explicit.to_string_lossy().into_owned();

    let resolved = ws.status_db(&ws.nested, &[("KINDLING_DB_PATH", &explicit_str)]);
    assert_eq!(resolved, explicit);
}

#[test]
fn kindling_repo_root_still_wins_when_cwd_is_inside_it() {
    let ws = Workspace::new();
    // A non-Git tree, so the override (not Git) decides the root.
    let outer = ws.home.join("outer");
    let inner = outer.join("inner");
    std::fs::create_dir_all(&inner).unwrap();
    let outer_str = outer.to_string_lossy().into_owned();

    let resolved = ws.status_db(&inner, &[("KINDLING_REPO_ROOT", &outer_str)]);
    assert_eq!(resolved, ws.db_for_root(&outer_str));
}

/// Inside a Git repository, a `KINDLING_REPO_ROOT` that contains cwd beats the
/// Git toplevel, whether the override is narrower than the repository or wider.
#[test]
fn kindling_repo_root_wins_over_a_conflicting_git_root() {
    let ws = Workspace::new();
    let git_db = ws.db_for_root(&ws.git_root());
    let narrower = ws.repo.join("src");
    let wider = ws.repo.parent().expect("repo has a parent").to_path_buf();

    for root in [narrower, wider] {
        let root_str = root.to_string_lossy().into_owned();
        let resolved = ws.status_db(&ws.nested, &[("KINDLING_REPO_ROOT", &root_str)]);
        assert_eq!(
            resolved,
            ws.db_for_root(&root_str),
            "override {root_str:?} should decide the root from {:?}",
            ws.nested
        );
        assert_ne!(
            resolved, git_db,
            "override {root_str:?} lost to the Git toplevel"
        );
    }
}

/// A `KINDLING_REPO_ROOT` that does not contain cwd is ignored: inside a Git
/// repository the Git toplevel decides the root. Containment is by whole path
/// component, so an override that is only a string prefix of cwd (`.../rep`
/// for `.../repo/...`) does not contain it.
#[test]
fn kindling_repo_root_outside_cwd_falls_back_to_the_git_root() {
    let ws = Workspace::new();
    let expected = ws.db_for_root(&ws.git_root());
    let elsewhere = ws.home.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let repo_str = ws.repo.to_string_lossy().into_owned();
    let prefix_only = repo_str
        .strip_suffix('o')
        .expect("repo path ends in \"repo\"")
        .to_string();

    for root in [elsewhere.to_string_lossy().into_owned(), prefix_only] {
        let resolved = ws.status_db(&ws.nested, &[("KINDLING_REPO_ROOT", &root)]);
        assert_eq!(
            resolved, expected,
            "override {root:?} does not contain {:?} and must fall back to Git",
            ws.nested
        );
    }
}

/// Outside Git, a `KINDLING_REPO_ROOT` that does not contain cwd is ignored and
/// cwd decides the root.
#[test]
fn kindling_repo_root_outside_cwd_falls_back_to_the_cwd_outside_git() {
    let ws = Workspace::new();
    let plain = ws.home.join("plain");
    let elsewhere = ws.home.join("elsewhere");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::create_dir_all(&elsewhere).unwrap();
    let elsewhere_str = elsewhere.to_string_lossy().into_owned();

    let resolved = ws.status_db(&plain, &[("KINDLING_REPO_ROOT", &elsewhere_str)]);
    assert_eq!(resolved, ws.db_for_root(&plain.to_string_lossy()));
}

#[test]
fn non_git_directory_still_routes_by_cwd() {
    let ws = Workspace::new();
    let plain = ws.home.join("plain");
    std::fs::create_dir_all(&plain).unwrap();

    let resolved = ws.status_db(&plain, &[]);
    assert_eq!(resolved, ws.db_for_root(&plain.to_string_lossy()));
}

/// `--via-daemon` from a subdirectory routes to the repository's project DB.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn via_daemon_subdir_routes_to_the_hook_project_db() {
    use std::time::Duration;

    let ws = Workspace::new();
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

    let expected = ws.db_for_root(&ws.git_root());
    let nested_db = ws.db_for_root(&ws.nested.to_string_lossy());
    let ws = std::sync::Arc::new(ws);
    let (from_subdir, from_root) = tokio::task::spawn_blocking({
        let ws = ws.clone();
        move || {
            let sub = ws.run(
                &ws.nested,
                &["--via-daemon", "log", "daemon subdir write", "--json"],
                &[],
            );
            let root = ws.run(
                &ws.repo,
                &["--via-daemon", "log", "daemon root write", "--json"],
                &[],
            );
            (sub, root)
        }
    })
    .await
    .unwrap();

    // Transport-level proof: the daemon itself served the `--via-daemon`
    // writes. Every data request opens its project in the daemon's own
    // per-session registry, so `/v1/health` records the repo's project id,
    // a side effect only the daemon can produce. If `--via-daemon` had
    // silently fallen back to embedded writes, the daemon would have served
    // nothing and this list would be empty.
    let client = kindling_client::Client::with_config(kindling_client::ClientConfig {
        socket_path: socket.clone(),
        port_path: kindling_home.join("kindling.port"),
        project_root: ws.git_root(),
        expected_schema_version: kindling_store::wire_version(),
        connect_timeout: Duration::from_secs(2),
        poll_interval: Duration::from_millis(10),
        spawn: kindling_client::Spawner::custom(|| {
            panic!("the daemon is already running; the client must not spawn it")
        }),
        transport: kindling_client::Transport::Uds,
        spawn_log_path: None,
    });
    let health = client.health().await.expect("daemon health");
    assert!(
        health
            .projects
            .contains(&kindling_store::project_id(&ws.git_root())),
        "the daemon did not serve the --via-daemon writes: projects = {:?}",
        health.projects
    );

    handle.abort();
    let _ = handle.await;

    assert_success(&from_subdir);
    assert_success(&from_root);

    // The embedded CLI, from either directory, sees both daemon writes: the
    // two modes resolve the same project database.
    for cwd in [&ws.repo, &ws.nested] {
        let out = ws.run(cwd, &["search", "daemon", "--json"], &[]);
        assert_success(&out);
        let text = stdout(&out);
        assert!(
            text.contains("daemon subdir write") && text.contains("daemon root write"),
            "embedded search from {cwd:?} should see both daemon writes, got: {text}"
        );
    }

    assert!(
        expected.exists(),
        "daemon did not write the repo project DB: {expected:?}"
    );
    assert!(
        !nested_db.exists(),
        "daemon wrote a subdir DB: {nested_db:?}"
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn via_daemon_and_embedded_isolate_repos_differing_by_trailing_space_or_cr() {
    use std::collections::BTreeSet;
    use std::time::Duration;

    let ws = Workspace::new();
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
    let (control, handle) = kindling_server::serve_control();
    let daemon_task = tokio::spawn(kindling_server::serve_with_options(
        config,
        kindling_server::ServeOptions::default(),
        control,
    ));
    assert!(handle.ready().await);

    let base = ws.repo.parent().unwrap().to_path_buf();
    let variants = [
        ("sibling", "distinct alpha"),
        ("sibling ", "distinct beta"),
        ("sibling\r", "distinct gamma"),
    ];
    let mut subdirs = Vec::new();
    let mut db_paths = BTreeSet::new();
    for (dir_name, _) in variants {
        let root_dir = base.join(dir_name);
        let sub_dir = root_dir.join("nested");
        std::fs::create_dir_all(&sub_dir).unwrap();
        let init = git(&root_dir).args(["init", "-q"]).output().expect("git");
        assert!(init.status.success());
        let expected_db = ws.db_for_root(&root_dir.to_string_lossy());
        assert!(db_paths.insert(expected_db.clone()));
        subdirs.push((root_dir, sub_dir, expected_db));
    }

    let ws = std::sync::Arc::new(ws);
    let subdirs_for_writes = subdirs.clone();
    tokio::task::spawn_blocking({
        let ws = ws.clone();
        move || {
            for ((_, sub_dir, _), (_, token)) in subdirs_for_writes.iter().zip(variants.iter()) {
                let out = ws.run(sub_dir, &["--via-daemon", "log", token, "--json"], &[]);
                assert_success(&out);
            }
        }
    })
    .await
    .unwrap();

    handle.shutdown();
    daemon_task.await.unwrap().unwrap();

    for ((root_dir, sub_dir, expected_db), (_, own_token)) in subdirs.iter().zip(variants.iter()) {
        assert!(
            expected_db.exists(),
            "daemon did not create isolated DB for {root_dir:?}: {expected_db:?}"
        );
        let out = ws.run(sub_dir, &["search", "distinct", "--json"], &[]);
        assert_success(&out);
        let text = stdout(&out);
        assert!(
            text.contains(own_token),
            "embedded search in {root_dir:?} missed its own daemon write {own_token}: {text}"
        );
        for (_, other_token) in variants {
            if other_token != *own_token {
                assert!(
                    !text.contains(other_token),
                    "project {root_dir:?} leaked {other_token} from a sibling repo: {text}"
                );
            }
        }
    }
}

// ---- Project-scoped recall (#343) -------------------------------------------

/// Insert an observation with an explicit `repoId` into `db`.
fn insert_row(db: &Path, id: &str, content: &str, repo_id: &str) {
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    let store = kindling_store::SqliteKindlingStore::open(db).unwrap();
    store
        .insert_observation(&kindling_types::Observation {
            id: id.to_string(),
            kind: kindling_types::ObservationKind::Message,
            content: content.to_string(),
            provenance: serde_json::Map::new(),
            ts: 1_700_000_000_000,
            scope_ids: kindling_types::ScopeIds {
                repo_id: Some(repo_id.to_string()),
                ..Default::default()
            },
            redacted: false,
        })
        .unwrap();
}

/// The ids of the candidates a `search --json` run returned.
fn candidate_ids(out: &Output) -> Vec<String> {
    assert_success(out);
    let v = json_stdout(out);
    let mut ids: Vec<String> = v["candidates"]
        .as_array()
        .expect("candidates")
        .iter()
        .map(|c| c["entity"]["id"].as_str().expect("entity.id").to_string())
        .collect();
    ids.sort();
    ids
}

/// Default `kindling search` covers the whole project database, whatever
/// `repoId` a row carries (a pre-#343 hook row stores the raw subdirectory).
/// An explicit `--repo` still filters exactly; `--all-repos` is still accepted.
#[test]
fn default_search_covers_the_project_database_and_repo_still_filters() {
    let ws = Workspace::new();
    let root = ws.git_root();
    let db = ws.db_for_root(&root);
    let nested = ws.nested.to_string_lossy().into_owned();
    insert_row(&db, "obs-root", "sharedmarker at the root", &root);
    insert_row(&db, "obs-sub", "sharedmarker in a subdir", &nested);
    let both = vec!["obs-root".to_string(), "obs-sub".to_string()];

    for cwd in [&ws.repo, &ws.nested] {
        let out = ws.run(cwd, &["search", "sharedmarker", "--json"], &[]);
        assert_eq!(candidate_ids(&out), both, "default search from {cwd:?}");
        let v = json_stdout(&out);
        assert!(
            v["provenance"]["scopeIds"].get("repoId").is_none(),
            "default search applied a repo filter: {v}"
        );
    }

    let out = ws.run(
        &ws.repo,
        &["search", "sharedmarker", "--json", "--repo", &root],
        &[],
    );
    assert_eq!(candidate_ids(&out), vec!["obs-root".to_string()]);

    let out = ws.run(
        &ws.repo,
        &["search", "sharedmarker", "--json", "--all-repos"],
        &[],
    );
    assert_eq!(candidate_ids(&out), both);
}

/// The issue's reproduction, through the real hooks and daemon: work captured
/// from a subdirectory is injected by SessionStart from the root and found by
/// `kindling search` (embedded and `--via-daemon`) from the root.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn subdirectory_captures_are_recalled_from_the_root() {
    use std::io::Write;
    use std::process::Stdio;
    use std::time::Duration;

    let ws = Workspace::new();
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

    let ws = std::sync::Arc::new(ws);
    let (session_start, embedded, via_daemon) = tokio::task::spawn_blocking({
        let ws = ws.clone();
        move || {
            let hook = |cwd: &Path, hook_type: &str, payload: serde_json::Value| {
                let mut child = Command::new(env!("CARGO_BIN_EXE_kindling"))
                    .args(["hook", hook_type])
                    .current_dir(cwd)
                    .env("HOME", &ws.home)
                    .env("USERPROFILE", &ws.home)
                    .env_remove("KINDLING_DB_PATH")
                    .env_remove("KINDLING_REPO_ROOT")
                    .env_remove("KINDLING_SOCK")
                    .env_remove("GIT_DIR")
                    .env_remove("GIT_WORK_TREE")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .expect("spawn hook");
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(payload.to_string().as_bytes())
                    .unwrap();
                child.wait_with_output().expect("hook output")
            };
            let tool = |cwd: &Path, command: &str| {
                let cwd_str = cwd.to_string_lossy().into_owned();
                let out = hook(
                    cwd,
                    "post-tool-use",
                    serde_json::json!({
                        "session_id": "s1",
                        "cwd": cwd_str,
                        "tool_name": "Bash",
                        "tool_input": { "command": command },
                    }),
                );
                assert_success(&out);
            };
            tool(&ws.repo, "echo rootmarker");
            tool(&ws.nested, "echo submarker");
            let repo = ws.repo.to_string_lossy().into_owned();
            let session_start = hook(
                &ws.repo,
                "session-start",
                serde_json::json!({ "session_id": "s2", "cwd": repo, "source": "startup" }),
            );
            let embedded = ws.run(&ws.repo, &["search", "submarker", "--json"], &[]);
            let via_daemon = ws.run(
                &ws.repo,
                &["--via-daemon", "search", "submarker", "--json"],
                &[],
            );
            (session_start, embedded, via_daemon)
        }
    })
    .await
    .unwrap();
    handle.abort();
    let _ = handle.await;

    assert_success(&session_start);
    let injected = stdout(&session_start);
    assert!(
        injected.contains("rootmarker") && injected.contains("submarker"),
        "session-start from the root should inject both captures, got: {injected}"
    );
    for (mode, out) in [("embedded", &embedded), ("via daemon", &via_daemon)] {
        assert_eq!(
            candidate_ids(out).len(),
            1,
            "{mode} search: {}",
            stdout(out)
        );
    }
}

// ---- Symlinked non-git directories (#344) ------------------------------------

/// A real non-Git directory and a symlink to it, both under the workspace's
/// temp base (outside the repository and outside `HOME`).
#[cfg(unix)]
fn symlinked_plain_dir(ws: &Workspace) -> (PathBuf, PathBuf) {
    let base = ws.home.parent().unwrap();
    let real = base.join("p");
    let link = base.join("plink");
    std::fs::create_dir_all(&real).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    (real, link)
}

/// Start an in-process daemon under the workspace's kindling home.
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

/// Run `kindling hook <hook_type>` in `cwd` with `payload` on stdin.
#[cfg(unix)]
fn run_hook(ws: &Workspace, cwd: &Path, hook_type: &str, payload: serde_json::Value) -> Output {
    use std::io::Write;
    use std::process::Stdio;

    let mut child = Command::new(env!("CARGO_BIN_EXE_kindling"))
        .args(["hook", hook_type])
        .current_dir(cwd)
        .env("HOME", &ws.home)
        .env("USERPROFILE", &ws.home)
        .env_remove("KINDLING_DB_PATH")
        .env_remove("KINDLING_REPO_ROOT")
        .env_remove("KINDLING_SOCK")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn hook");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    child.wait_with_output().expect("hook output")
}

/// The issue's reproduction: hooks run from a non-Git directory and from a
/// symlink to it write one project database, the real path's.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn hooks_from_a_symlinked_non_git_dir_write_one_project_db() {
    let ws = std::sync::Arc::new(Workspace::new());
    let (real, link) = symlinked_plain_dir(&ws);
    let handle = start_daemon(&ws).await;

    let outs = tokio::task::spawn_blocking({
        let ws = ws.clone();
        let (real, link) = (real.clone(), link.clone());
        move || {
            [
                (&real, "s-real", "echo realmarker"),
                (&link, "s-link", "echo linkmarker"),
            ]
            .map(|(cwd, session, command)| {
                run_hook(
                    &ws,
                    cwd,
                    "post-tool-use",
                    serde_json::json!({
                        "session_id": session,
                        "cwd": cwd.to_string_lossy(),
                        "tool_name": "Bash",
                        "tool_input": { "command": command },
                    }),
                )
            })
        }
    })
    .await
    .unwrap();
    handle.abort();
    let _ = handle.await;
    for out in &outs {
        assert_success(out);
    }

    let projects: Vec<PathBuf> = std::fs::read_dir(ws.kindling_home().join("projects"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(
        projects.len(),
        1,
        "expected one project dir, got {projects:?}"
    );
    let expected = ws.db_for_root(&real.to_string_lossy());
    assert!(
        expected.exists(),
        "hooks did not write the real path's DB: {expected:?}"
    );
}

/// The embedded CLI run from the symlink opens the real path's database.
#[cfg(unix)]
#[test]
fn embedded_cli_from_a_symlinked_non_git_dir_opens_the_real_db() {
    let ws = Workspace::new();
    let (real, link) = symlinked_plain_dir(&ws);

    let expected = ws.db_for_root(&real.to_string_lossy());
    assert_eq!(ws.status_db(&real, &[]), expected);
    assert_eq!(ws.status_db(&link, &[]), expected);
}

/// `--via-daemon` from the symlink finds a row written from the real path.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn via_daemon_from_a_symlinked_non_git_dir_reads_the_real_db() {
    let ws = std::sync::Arc::new(Workspace::new());
    let (real, link) = symlinked_plain_dir(&ws);
    let handle = start_daemon(&ws).await;

    let (write, read) = tokio::task::spawn_blocking({
        let ws = ws.clone();
        move || {
            let write = ws.run(
                &real,
                &["--via-daemon", "log", "symlinkmarker written"],
                &[],
            );
            let read = ws.run(
                &link,
                &["--via-daemon", "search", "symlinkmarker", "--json"],
                &[],
            );
            (write, read)
        }
    })
    .await
    .unwrap();
    handle.abort();
    let _ = handle.await;

    assert_success(&write);
    assert_eq!(candidate_ids(&read).len(), 1, "search: {}", stdout(&read));
}
