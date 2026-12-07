//! `ClientConfig::for_cwd` resolves the project root; `defaults` does not (#344).
//!
//! This binary holds one test because it changes the process's current
//! directory, which every test in a binary shares.

use std::path::Path;
use std::process::Command;

use kindling_client::{resolve_project_root, ClientConfig};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .expect("git");
    assert!(out.status.success(), "git {args:?} failed: {out:?}");
    let s = String::from_utf8(out.stdout).unwrap();
    s.strip_suffix('\n').unwrap_or(&s).to_string()
}

#[test]
fn for_cwd_uses_the_git_toplevel_and_defaults_keeps_the_raw_cwd() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let sub = repo.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    git(&repo, &["init", "-q"]);
    let toplevel = git(&sub, &["rev-parse", "--show-toplevel"]);

    std::env::set_current_dir(&sub).unwrap();
    let cwd = std::env::current_dir()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let for_cwd = ClientConfig::for_cwd().unwrap();
    let defaults = ClientConfig::defaults().unwrap();

    assert_eq!(for_cwd.project_root, toplevel);
    assert_eq!(for_cwd.project_root, resolve_project_root(&cwd));
    assert_eq!(defaults.project_root, cwd);
    assert_ne!(defaults.project_root, for_cwd.project_root);

    // Everything else is the defaults.
    assert_eq!(for_cwd.socket_path, defaults.socket_path);
    assert_eq!(for_cwd.port_path, defaults.port_path);
    assert_eq!(
        for_cwd.expected_schema_version,
        defaults.expected_schema_version
    );
    assert_eq!(for_cwd.connect_timeout, defaults.connect_timeout);
}
