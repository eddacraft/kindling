//! `ClientConfig::for_cwd` resolves the project root; `defaults` does not (#344).
//!
//! This binary holds one test because it changes the process's current
//! directory, which every test in a binary shares. [`CwdGuard`] serialises
//! that change through a lock and undoes it before the fixture is removed.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};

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

/// Held while a test runs with a changed current directory, so two tests in
/// this binary can never interleave their changes.
static CWD_LOCK: Mutex<()> = Mutex::new(());

/// Moves the process into a directory and moves it back when dropped, which
/// also happens while unwinding from a failed assertion (#547).
///
/// Declare it after the `TempDir` it points into. Locals drop in reverse order
/// of declaration, so the guard leaves the directory before the `TempDir`
/// deletes it; Windows cannot delete a directory that is a process's cwd.
struct CwdGuard {
    original: PathBuf,
    _lock: MutexGuard<'static, ()>,
}

impl CwdGuard {
    fn enter(dir: &Path) -> Self {
        // A test that panicked while holding the lock still restored the cwd
        // in its own drop, so a poisoned lock is safe to take.
        let lock = CWD_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let original = std::env::current_dir().unwrap();
        std::env::set_current_dir(dir).unwrap();
        CwdGuard {
            original,
            _lock: lock,
        }
    }
}

impl Drop for CwdGuard {
    fn drop(&mut self) {
        // Runs before `_lock` is released. Report rather than panic: a panic
        // here during unwinding would abort the test binary.
        if let Err(err) = std::env::set_current_dir(&self.original) {
            eprintln!("could not restore cwd {:?}: {err}", self.original);
        }
    }
}

#[test]
fn for_cwd_uses_the_git_toplevel_and_defaults_keeps_the_raw_cwd() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let sub = repo.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    git(&repo, &["init", "-q"]);
    let toplevel = git(&sub, &["rev-parse", "--show-toplevel"]);

    let _cwd = CwdGuard::enter(&sub);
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
