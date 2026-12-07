//! Output-path safety: refuse to overwrite the source database.
//!
//! `export` and `browse` write to a caller-chosen path after reading the
//! database. A destination that resolves to the database itself would
//! truncate the SQLite file, so every write is checked first.
//!
//! File identity comes from the `same-file` crate on every platform: device
//! and inode on Unix, volume serial number and file index on Windows. Before
//! #431 the Windows build compared paths only, so a hard link to the database
//! under another name passed the check and was truncated.

use std::fs::OpenOptions;
use std::path::Path;

use same_file::Handle;

use crate::{CliError, CliResult};

/// Reject `output` when it refers to the same file as `db`.
///
/// Covers the direct path, a symlink to the database, and a hard-link alias.
/// An output path that does not exist yet is always allowed.
pub(crate) fn ensure_not_database(output: &Path, db: &Path) -> CliResult {
    if same_file(output, db) {
        return Err(refusal(output, db));
    }
    Ok(())
}

fn refusal(output: &Path, db: &Path) -> CliError {
    CliError::Invalid(format!(
        "refusing to write to {}: it is the source database ({})",
        output.display(),
        db.display()
    ))
}

/// Whether `a` and `b` resolve to the same file.
fn same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }

    // Canonical paths resolve symlinks and `..` components.
    if let (Ok(ca), Ok(cb)) = (a.canonicalize(), b.canonicalize()) {
        if ca == cb {
            return true;
        }
    }

    // Reading file identity opens the path, and opening a special file can
    // block (a FIFO waits for a writer) or have side effects. The database is
    // a regular file, so only a regular file can be it: anything else is
    // never compared here. `metadata` follows symlinks, so a symlink to the
    // database still reaches the comparison. A path that does not exist yet
    // is not the database either; `open_output_verified` checks again once it
    // is open.
    if !a.metadata().is_ok_and(|m| m.is_file()) {
        return false;
    }

    // File identity follows symlinks, so a symlink to the database and a
    // hard link to it both report the database's identity.
    same_file::is_same_file(a, b).unwrap_or(false)
}

/// Open `output` for writing, refusing to write through to the database.
///
/// The file is opened first, without truncation, and the opened handle's
/// identity is compared with `db`. A symlink or hard link created after the
/// pre-check is therefore still rejected before any truncation, closing the
/// check-then-act race. The returned file is positioned at the start and
/// truncated only after the check.
///
/// When the output is a regular file whose identity cannot be read, the write
/// is refused: truncating a file that might be the database is never the safe
/// default. Special files (`/dev/null`, `NUL`, FIFOs) are never truncated, so
/// they are still allowed when their identity is unavailable.
pub(crate) fn open_output_verified(output: &Path, db: &Path) -> Result<std::fs::File, CliError> {
    // Deliberately no `truncate` here: the identity check must run before the
    // file is truncated, so an alias to the database is rejected first.
    #[allow(clippy::suspicious_open_options)]
    let file = OpenOptions::new().write(true).create(true).open(output)?;
    let is_regular = file.metadata()?.is_file();
    match same_file_handle(&file, db) {
        Some(false) => {}
        Some(true) => return Err(refusal(output, db)),
        None if is_regular => {
            return Err(CliError::Invalid(format!(
                "refusing to write to {}: cannot confirm it is not the source database ({})",
                output.display(),
                db.display()
            )))
        }
        None => {}
    }
    // Truncate only regular files: `set_len` fails on `/dev/null`, FIFOs, and
    // other special files that `std::fs::write` accepts. A newly opened
    // non-append file is already positioned at offset 0.
    if is_regular {
        file.set_len(0)?;
    }
    Ok(file)
}

/// Whether the open file and `db` are the same file, or `None` when either
/// identity cannot be read.
///
/// The comparison uses the open handle, not the output path, so it describes
/// the file that would be truncated even if the path has been swapped since.
fn same_file_handle(file: &std::fs::File, db: &Path) -> Option<bool> {
    let opened = Handle::from_file(file.try_clone().ok()?).ok()?;
    let database = Handle::from_path(db).ok()?;
    Some(opened == database)
}

#[cfg(test)]
mod tests {
    use super::{ensure_not_database, open_output_verified, same_file, same_file_handle};

    #[test]
    fn identical_paths_are_the_same_file() {
        let p = std::path::Path::new("/tmp/kindling.db");
        assert!(same_file(p, p));
        assert!(ensure_not_database(p, p).is_err());
    }

    #[test]
    fn distinct_paths_are_allowed() {
        let a = std::path::Path::new("/tmp/out.json");
        let b = std::path::Path::new("/tmp/kindling.db");
        assert!(!same_file(a, b));
        assert!(ensure_not_database(a, b).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_alias_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("kindling.db");
        std::fs::write(&db, b"db").unwrap();

        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&db, &link).unwrap();
        assert!(same_file(&link, &db));
        assert!(ensure_not_database(&link, &db).is_err());
    }

    // Runs on every platform, Windows included (#431).
    #[test]
    fn hard_link_alias_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("kindling.db");
        std::fs::write(&db, b"db").unwrap();

        let hard = dir.path().join("hard.json");
        std::fs::hard_link(&db, &hard).unwrap();
        assert!(same_file(&hard, &db));
        assert!(ensure_not_database(&hard, &db).is_err());
    }

    #[test]
    fn missing_output_is_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("kindling.db");
        std::fs::write(&db, b"db").unwrap();
        let missing = dir.path().join("missing.json");
        assert!(ensure_not_database(&missing, &db).is_ok());
    }

    /// The pre-check must not open a special file: opening a FIFO for reading
    /// blocks until a writer appears, so `export out.fifo` would hang before
    /// it ever wrote (#431 verification).
    #[cfg(unix)]
    #[test]
    fn pre_check_does_not_block_on_a_fifo() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("kindling.db");
        std::fs::write(&db, b"db").unwrap();
        let fifo = dir.path().join("out.fifo");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("run mkfifo");
        assert!(made.success(), "mkfifo failed");

        let (tx, rx) = std::sync::mpsc::channel();
        let (out, dbp) = (fifo.clone(), db.clone());
        std::thread::spawn(move || {
            let _ = tx.send(ensure_not_database(&out, &dbp).is_ok());
        });
        let allowed = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("ensure_not_database blocked on a FIFO");
        assert!(allowed);
    }

    #[cfg(unix)]
    #[test]
    fn open_output_verified_rejects_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("kindling.db");
        std::fs::write(&db, b"db").unwrap();

        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&db, &link).unwrap();
        assert!(open_output_verified(&link, &db).is_err());
        assert_eq!(std::fs::read(&db).unwrap(), b"db");
    }

    // Runs on every platform, Windows included (#431). This is the
    // check-then-act path: the pre-check is skipped, as when the alias is
    // created after `ensure_not_database` ran.
    #[test]
    fn open_output_verified_rejects_a_hard_link() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("kindling.db");
        std::fs::write(&db, b"db").unwrap();

        let hard = dir.path().join("hard.json");
        std::fs::hard_link(&db, &hard).unwrap();
        assert!(open_output_verified(&hard, &db).is_err());
        assert_eq!(std::fs::read(&db).unwrap(), b"db");
    }

    #[test]
    fn same_file_handle_compares_the_opened_file() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("kindling.db");
        std::fs::write(&db, b"db").unwrap();
        let hard = dir.path().join("hard.json");
        std::fs::hard_link(&db, &hard).unwrap();
        let other = dir.path().join("other.json");
        std::fs::write(&other, b"x").unwrap();

        let opened = std::fs::OpenOptions::new().write(true).open(&hard).unwrap();
        assert_eq!(same_file_handle(&opened, &db), Some(true));
        let opened = std::fs::OpenOptions::new()
            .write(true)
            .open(&other)
            .unwrap();
        assert_eq!(same_file_handle(&opened, &db), Some(false));
    }

    #[test]
    fn open_output_verified_allows_a_normal_file() {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("kindling.db");
        std::fs::write(&db, b"db").unwrap();
        let out = dir.path().join("out.json");

        let mut file = open_output_verified(&out, &db).unwrap();
        file.write_all(b"{}").unwrap();
        drop(file);

        assert_eq!(std::fs::read(&out).unwrap(), b"{}");
        assert_eq!(std::fs::read(&db).unwrap(), b"db");
    }

    #[test]
    fn open_output_verified_truncates_an_existing_file() {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("kindling.db");
        std::fs::write(&db, b"db").unwrap();
        let out = dir.path().join("out.json");
        std::fs::write(&out, b"previous longer content").unwrap();

        let mut file = open_output_verified(&out, &db).unwrap();
        file.write_all(b"{}").unwrap();
        drop(file);

        assert_eq!(std::fs::read(&out).unwrap(), b"{}");
    }

    #[cfg(unix)]
    #[test]
    fn open_output_verified_allows_special_files() {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("kindling.db");
        std::fs::write(&db, b"db").unwrap();

        let mut file = open_output_verified(std::path::Path::new("/dev/null"), &db).unwrap();
        file.write_all(b"{}").unwrap();
    }
}
