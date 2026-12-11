//! Project-root resolution: one rule for every Rust integration.
//!
//! The daemon routes each request to a per-project database by hashing the
//! project root string byte for byte (`sha256(root)[:12]`), so every
//! integration that writes or reads a project must resolve a directory to the
//! same string. [`resolve_project_root`] is that rule. The Claude Code hooks
//! and every `kindling` CLI path call it; SDK users opt in through
//! [`ClientConfig::for_cwd`](crate::ClientConfig::for_cwd).
//! [`ClientConfig::defaults`](crate::ClientConfig::defaults) does not use it.
//!
//! Precedence, highest first:
//!
//! 1. `KINDLING_REPO_ROOT`, when it is non-empty and cwd is that directory or
//!    beneath it. The check is lexical: both paths are made absolute and their
//!    `.` and `..` segments resolved, then compared by whole component, so
//!    `/work/repo-copy` is not inside `/work/repo`. The raw env value is
//!    returned. Symlinks are not followed here, so a cwd reached through a
//!    symlink can miss the override and fall through to the next steps.
//! 2. `git rev-parse --show-toplevel`, run in cwd with `GIT_DIR` and
//!    `GIT_WORK_TREE` cleared. Git's output is returned minus one trailing
//!    newline and is never post-processed: on Windows it keeps git's forward
//!    slashes.
//! 3. The canonical (symlink-resolved) path of the lexically resolved cwd, or
//!    the lexical path when it cannot be canonicalised (it does not exist, or
//!    a mapped drive is offline). `..` is resolved lexically **before** the
//!    filesystem is asked, matching Node's `realpath(path.resolve(cwd))`.
//!    On Windows the canonical path's `\\?\X:\` and `\\?\UNC\server\share\`
//!    verbatim prefixes are always stripped, to `X:\` and
//!    `\\server\share\`, matching Node's `fs.realpathSync.native`. Any other
//!    verbatim form (`\\?\Volume{..}`, `\\?\GLOBALROOT`) has no plain
//!    equivalent, so the lexical path is used instead.
//!
//! Steps 1 and 2 must keep their output byte for byte: any change orphans
//! existing project databases. Bind mounts are not resolved (they are not
//! symlinks), and linked git worktrees each get their own root.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::Command;

/// Resolve the project root for `cwd`, the string the daemon hashes to choose a
/// project database.
///
/// The rule is `KINDLING_REPO_ROOT` (when cwd is inside it), else the git
/// toplevel, else the canonical cwd (see the [module docs](self) for the
/// details). Runs `git` once, unless the override applies.
///
/// A relative `cwd` is resolved against the process's current directory.
pub fn resolve_project_root(cwd: impl AsRef<Path>) -> String {
    resolve_project_root_with(cwd.as_ref(), std::env::var_os("KINDLING_REPO_ROOT"))
}

/// [`resolve_project_root`] with the `KINDLING_REPO_ROOT` value injected, so
/// tests can exercise the override without mutating the (process-global, and
/// therefore racy under parallel tests) environment.
fn resolve_project_root_with(cwd: &Path, env_root: Option<OsString>) -> String {
    let lexical = lexical_resolve(cwd);

    // (1) KINDLING_REPO_ROOT, only when cwd is inside it.
    if let Some(root) = env_root {
        let root = root.to_string_lossy().into_owned();
        if !root.is_empty() && lexical.starts_with(lexical_resolve(Path::new(&root))) {
            return root;
        }
    }

    // (2) git rev-parse --show-toplevel, run in cwd.
    if let Some(toplevel) = git_toplevel(cwd) {
        return toplevel;
    }

    // (3) The canonical cwd, else the lexical one.
    canonical_root(&lexical).unwrap_or_else(|| lossy(&lexical))
}

/// `git rev-parse --show-toplevel` in `cwd`, minus one trailing newline;
/// `None` on any failure or empty output.
///
/// Must stay git's raw output (no separator normalisation): the project root
/// is hashed into the per-project DB path, so any change would orphan
/// databases.
fn git_toplevel(cwd: &Path) -> Option<String> {
    let output = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8(output.stdout).ok()?;
    let root = strip_trailing_git_newline(&stdout, cfg!(windows));
    (!root.is_empty()).then(|| root.to_string())
}

/// Strip the single line terminator Git appends to `--show-toplevel`.
///
/// On POSIX, Git always appends `\n`, and `\r` is a valid filename byte, so
/// stripping `\r\n` or `\r` would collapse `/work/repo\r` onto `/work/repo`.
/// On Windows, `\r` and `\n` are illegal in filenames and CRT line endings may
/// use `\r\n`.
fn strip_trailing_git_newline(stdout: &str, windows: bool) -> &str {
    if windows {
        stdout
            .strip_suffix("\r\n")
            .or_else(|| stdout.strip_suffix('\n'))
            .unwrap_or(stdout)
    } else {
        stdout.strip_suffix('\n').unwrap_or(stdout)
    }
}

/// The canonical path of `lexical` in its plain form, or `None` when it cannot
/// be canonicalised or has no plain form.
fn canonical_root(lexical: &Path) -> Option<String> {
    let canonical = std::fs::canonicalize(lexical).ok()?;
    let prefix = match canonical.components().next() {
        Some(Component::Prefix(p)) => Some(p.kind()),
        _ => None,
    };
    strip_verbatim(prefix, &lossy(&canonical))
}

/// The plain form of a canonical path whose first component parsed as
/// `prefix`: strip a `\\?\X:` or `\\?\UNC\` verbatim prefix, keep a path with
/// no verbatim prefix as it is, and return `None` for any other verbatim form.
///
/// The strip is unconditional (no exception for long, reserved or
/// trailing-dot paths), matching libuv and Node's `fs.realpathSync.native`:
/// the root is only hashed, never opened.
///
/// Pure (the prefix is a parameter), so it is tested on every platform.
fn strip_verbatim(prefix: Option<Prefix<'_>>, path: &str) -> Option<String> {
    match prefix {
        Some(Prefix::VerbatimDisk(_)) => path.strip_prefix(r"\\?\").map(str::to_string),
        Some(Prefix::VerbatimUNC(..)) => path
            .strip_prefix(r"\\?\UNC\")
            .map(|rest| format!(r"\\{rest}")),
        Some(Prefix::Verbatim(_)) => None,
        _ => Some(path.to_string()),
    }
}

/// An absolute, lexically normalised path, the equivalent of Node's
/// `path.resolve(cwd)`. Does not touch the filesystem.
fn lexical_resolve(cwd: &Path) -> PathBuf {
    let absolute = if cwd.is_absolute() {
        cwd.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(cwd)
    };
    normalize(&absolute)
}

/// Resolve `.` and `..` segments without touching the filesystem. `..` above
/// the root stays at the root.
fn normalize(path: &Path) -> PathBuf {
    let mut out: Vec<Component> = Vec::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                if matches!(out.last(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !matches!(
                    out.last(),
                    Some(Component::RootDir) | Some(Component::Prefix(_))
                ) {
                    out.push(component);
                }
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    let mut buf = PathBuf::new();
    for c in out {
        buf.push(c.as_os_str());
    }
    buf
}

fn lossy(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    const VECTORS: &str = include_str!("../tests/fixtures/project-root-vectors.json");

    fn vectors() -> serde_json::Value {
        serde_json::from_str(VECTORS).expect("project-root-vectors.json")
    }

    fn rows<'a>(v: &'a serde_json::Value, pointer: &str) -> &'a Vec<serde_json::Value> {
        v.pointer(pointer)
            .and_then(|rows| rows.as_array())
            .unwrap_or_else(|| panic!("vector table {pointer}"))
    }

    // ---- KINDLING_REPO_ROOT (vectors a, b) -----------------------------------

    #[test]
    fn env_root_used_when_cwd_is_under_it() {
        assert_eq!(
            resolve_project_root_with(
                Path::new("/home/u/proj/sub/dir"),
                Some("/home/u/proj".into())
            ),
            "/home/u/proj"
        );
    }

    #[test]
    fn env_root_used_for_the_exact_root() {
        assert_eq!(
            resolve_project_root_with(Path::new("/home/u/proj"), Some("/home/u/proj".into())),
            "/home/u/proj"
        );
    }

    #[test]
    fn env_root_returned_raw_not_normalised() {
        assert_eq!(
            resolve_project_root_with(
                Path::new("/home/u/proj/sub"),
                Some("/home/u/./proj/".into())
            ),
            "/home/u/./proj/"
        );
    }

    #[test]
    fn env_root_ignored_when_cwd_outside_it() {
        let root =
            resolve_project_root_with(Path::new("/tmp/elsewhere/x"), Some("/home/u/proj".into()));
        assert_ne!(root, "/home/u/proj");
    }

    #[test]
    fn env_root_ignored_when_empty() {
        let root = resolve_project_root_with(Path::new("/tmp/elsewhere/x"), Some(OsString::new()));
        assert_ne!(root, "");
    }

    #[test]
    fn env_root_ignored_for_sibling_prefix() {
        let root =
            resolve_project_root_with(Path::new("/work/repo-copy"), Some("/work/repo".into()));
        assert_ne!(root, "/work/repo");
    }

    #[test]
    fn env_root_relative_honoured_when_cwd_is_under_it() {
        assert_eq!(
            resolve_project_root_with(Path::new("repo/src"), Some("repo".into())),
            "repo"
        );
        assert_eq!(
            resolve_project_root_with(Path::new("repo/src"), Some("./repo".into())),
            "./repo"
        );
    }

    #[test]
    fn env_root_relative_ignored_for_sibling_prefix() {
        let root = resolve_project_root_with(Path::new("repo-copy"), Some("repo".into()));
        assert_ne!(root, "repo");
    }

    // ---- git toplevel (vector c) ----------------------------------------------

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?} failed: {out:?}");
    }

    fn raw_toplevel(dir: &Path) -> String {
        let out = Command::new("git")
            .args(["rev-parse", "--show-toplevel"])
            .current_dir(dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .expect("git");
        let s = String::from_utf8(out.stdout).unwrap();
        s.strip_suffix('\n').unwrap_or(&s).to_string()
    }

    #[test]
    fn git_subdirectory_resolves_to_raw_toplevel() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let sub = repo.join("src").join("deep");
        std::fs::create_dir_all(&sub).unwrap();
        git(&repo, &["init", "-q"]);

        let expected = raw_toplevel(&sub);
        assert_eq!(resolve_project_root_with(&sub, None), expected);
        assert_eq!(resolve_project_root_with(&repo, None), expected);
    }

    #[test]
    fn git_toplevel_wins_over_an_env_root_cwd_is_not_inside() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        let elsewhere = dir.path().join("elsewhere");

        let root = resolve_project_root_with(&repo, Some(elsewhere.into_os_string()));
        assert_eq!(root, raw_toplevel(&repo));
    }

    #[test]
    fn strip_trailing_git_newline_preserves_posix_cr_and_strips_windows_crlf() {
        assert_eq!(
            strip_trailing_git_newline("/tmp/repo\r\n", false),
            "/tmp/repo\r"
        );
        assert_eq!(
            strip_trailing_git_newline("/tmp/repo\n\n", false),
            "/tmp/repo\n"
        );
        assert_eq!(
            strip_trailing_git_newline("/tmp/repo \n", false),
            "/tmp/repo "
        );
        assert_eq!(
            strip_trailing_git_newline("C:/work/repo\r\n", true),
            "C:/work/repo"
        );
        assert_eq!(
            strip_trailing_git_newline("C:/work/repo\n", true),
            "C:/work/repo"
        );
    }

    #[cfg(unix)]
    #[test]
    fn git_repositories_with_trailing_cr_or_whitespace_keep_distinct_roots() {
        use std::collections::BTreeSet;

        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let names = ["repo", "repo\r", "repo ", "repo\t", "repo\n"];
        let mut resolved_roots = BTreeSet::new();
        for name in names {
            let repo = base.join(name);
            let sub = repo.join("sub");
            std::fs::create_dir_all(&sub).unwrap();
            git(&repo, &["init", "-q"]);

            let expected = lossy(&repo);
            assert_eq!(
                resolve_project_root_with(&repo, None),
                expected,
                "repo {name:?}"
            );
            assert_eq!(
                resolve_project_root_with(&sub, None),
                expected,
                "subdir of {name:?}"
            );
            assert!(
                resolved_roots.insert(expected),
                "distinct git repository {name:?} collapsed onto an existing root"
            );
        }
    }

    // ---- canonical fallback (vectors d, e, f, g) ------------------------------

    #[test]
    fn non_git_real_dir_resolves_to_its_canonical_path() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();

        let expected = std::fs::canonicalize(&plain).unwrap();
        let expected = strip_verbatim(prefix_of(&expected), &lossy(&expected)).unwrap();
        assert_eq!(resolve_project_root_with(&plain, None), expected);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_to_non_git_dir_resolves_to_the_target() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("p");
        let link = dir.path().join("plink");
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let expected = lossy(&std::fs::canonicalize(&real).unwrap());
        assert_eq!(resolve_project_root_with(&link, None), expected);
        assert_eq!(resolve_project_root_with(&real, None), expected);
    }

    #[test]
    fn nonexistent_non_git_path_resolves_lexically() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does").join("not").join("exist");

        assert_eq!(resolve_project_root_with(&missing, None), lossy(&missing));
    }

    #[test]
    fn dot_segments_are_normalised_before_resolution() {
        let dir = tempfile::tempdir().unwrap();
        // Not canonicalised: on Windows that gives a `\\?\` path, in which
        // `..` is a literal name rather than a parent step.
        let base = dir.path();
        std::fs::create_dir_all(base.join("a").join("c")).unwrap();
        // `b` does not exist: lexical normalisation removes it before the
        // filesystem is asked, as `path.resolve` does.
        let input = base.join("a").join("b").join("..").join("c");

        let expected = std::fs::canonicalize(base.join("a").join("c")).unwrap();
        let expected = strip_verbatim(prefix_of(&expected), &lossy(&expected)).unwrap();
        assert_eq!(resolve_project_root_with(&input, None), expected);
    }

    /// `..` after a symlink is resolved lexically first (`link/..` is the
    /// link's parent), not physically (the target's parent).
    #[cfg(unix)]
    #[test]
    fn parent_of_a_symlink_is_lexical() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let target = base.join("deep").join("target");
        std::fs::create_dir_all(&target).unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        assert_eq!(
            resolve_project_root_with(&link.join(".."), None),
            lossy(&base)
        );
    }

    /// Characterisation (unchanged behaviour): the override check is lexical,
    /// so a cwd reached through a symlink misses an override written as the
    /// real path, and falls through to the canonical cwd.
    #[cfg(unix)]
    #[test]
    fn symlinked_cwd_misses_an_override_given_as_the_real_path() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let real = base.join("real");
        let sub = real.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let override_root = lossy(&real);

        assert_eq!(
            resolve_project_root_with(&sub, Some(override_root.clone().into())),
            override_root
        );
        assert_eq!(
            resolve_project_root_with(&link.join("sub"), Some(override_root.into())),
            lossy(&sub)
        );
    }

    // ---- shared vectors -------------------------------------------------------

    fn prefix_of(path: &Path) -> Option<Prefix<'_>> {
        match path.components().next() {
            Some(Component::Prefix(p)) => Some(p.kind()),
            _ => None,
        }
    }

    /// The `std::path::Prefix` a vector row names, borrowing from its input.
    fn vector_prefix<'a>(kind: Option<&str>, input: &'a str) -> Option<Prefix<'a>> {
        let parts: Vec<&str> = input.trim_start_matches('\\').split('\\').collect();
        let drive = |s: &str| s.as_bytes()[0];
        match kind? {
            "VerbatimDisk" => Some(Prefix::VerbatimDisk(drive(parts[1]))),
            "VerbatimUNC" => Some(Prefix::VerbatimUNC(
                OsStr::new(parts[2]),
                OsStr::new(parts[3]),
            )),
            "Verbatim" => Some(Prefix::Verbatim(OsStr::new(parts[1]))),
            "Disk" => Some(Prefix::Disk(drive(parts[0]))),
            "UNC" => Some(Prefix::UNC(OsStr::new(parts[0]), OsStr::new(parts[1]))),
            other => panic!("unknown prefix kind {other}"),
        }
    }

    #[test]
    fn strip_verbatim_matches_the_shared_vectors() {
        let v = vectors();
        for row in rows(&v, "/stripVerbatim") {
            let input = row["input"].as_str().unwrap();
            let prefix = vector_prefix(row["prefix"].as_str(), input);
            let expected = row["expected"].as_str().map(str::to_string);
            assert_eq!(strip_verbatim(prefix, input), expected, "row {row}");
        }
    }

    /// On Windows, std parses each vector input to the prefix kind the row
    /// names, so the table describes what `canonicalize` really hands over.
    #[cfg(windows)]
    #[test]
    fn strip_verbatim_vector_prefixes_match_std() {
        let v = vectors();
        for row in rows(&v, "/stripVerbatim") {
            let input = row["input"].as_str().unwrap();
            let named = vector_prefix(row["prefix"].as_str(), input);
            let parsed = prefix_of(Path::new(input));
            assert_eq!(
                parsed.map(|p| std::mem::discriminant(&p)),
                named.map(|p| std::mem::discriminant(&p)),
                "row {row}"
            );
        }
    }

    #[test]
    fn normalize_matches_the_shared_vectors() {
        let table = if cfg!(windows) {
            "/normalize/win32"
        } else {
            "/normalize/posix"
        };
        let v = vectors();
        for row in rows(&v, table) {
            let input = row["input"].as_str().unwrap();
            let expected = row["expected"].as_str().unwrap();
            assert_eq!(lossy(&normalize(Path::new(input))), expected, "row {row}");
        }
    }

    // ---- Windows real filesystem ---------------------------------------------

    #[cfg(windows)]
    mod windows_fs {
        use super::super::*;

        fn assert_plain(root: &str) {
            assert!(!root.starts_with(r"\\?\"), "verbatim root: {root}");
        }

        /// A temp dir under the runner's 8.3 profile path (`RUNNER~1`) resolves
        /// to its long form, without a verbatim prefix.
        #[test]
        fn temp_dir_resolves_to_a_plain_long_path() {
            let dir = tempfile::tempdir().unwrap();
            let plain = dir.path().join("plain");
            std::fs::create_dir_all(&plain).unwrap();

            let root = resolve_project_root_with(&plain, None);
            assert_plain(&root);
            if lossy(&plain).contains("~1") {
                assert!(!root.contains("~1"), "8.3 name kept: {root}");
            }
            assert_eq!(resolve_project_root_with(Path::new(&root), None), root);
        }

        #[test]
        fn lowercase_drive_letter_resolves_like_uppercase() {
            let dir = tempfile::tempdir().unwrap();
            let plain = dir.path().join("plain");
            std::fs::create_dir_all(&plain).unwrap();
            let upper = resolve_project_root_with(&plain, None);
            let mut lower = upper.clone();
            lower.replace_range(0..1, &upper[0..1].to_ascii_lowercase());

            let root = resolve_project_root_with(Path::new(&lower), None);
            assert_plain(&root);
            assert_eq!(root, upper);
        }

        /// A junction needs no privilege, so this always runs.
        #[test]
        fn junction_resolves_to_its_target() {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("target");
            let junction = dir.path().join("junction");
            std::fs::create_dir_all(&target).unwrap();
            let status = Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(&junction)
                .arg(&target)
                .status()
                .expect("mklink /J");
            assert!(status.success(), "mklink /J failed");

            let root = resolve_project_root_with(&junction, None);
            assert_plain(&root);
            assert_eq!(root, resolve_project_root_with(&target, None));
        }

        /// A directory symlink needs Developer Mode or elevation; skipped
        /// when the runner cannot create one.
        #[test]
        fn symlink_resolves_to_its_target_when_permitted() {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("target");
            let link = dir.path().join("link");
            std::fs::create_dir_all(&target).unwrap();
            if let Err(e) = std::os::windows::fs::symlink_dir(&target, &link) {
                eprintln!("skipping: cannot create a directory symlink: {e}");
                return;
            }

            let root = resolve_project_root_with(&link, None);
            assert_plain(&root);
            assert_eq!(root, resolve_project_root_with(&target, None));
        }
    }
}
