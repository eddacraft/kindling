//! Which filesystem a benchmark's data directory is on, and whether a keyed
//! durable write there measures real durability (KINTEG-015e).
//!
//! The crate forbids `unsafe`, so this reads the mount table instead of
//! calling `statfs`: `/proc/self/mountinfo` on Linux and `mount` output on
//! macOS. The deepest mount point that contains the directory wins.

use std::path::{Component, Path};

use serde::{Deserialize, Serialize};

/// Filesystems on a real disk, where an fsync reaches stable storage. Memory
/// filesystems (tmpfs, ramfs), overlays and anything unrecognised do not
/// measure durability, so the release gate cannot pass on them.
const DISK_FILESYSTEMS: &[&str] = &["ext4", "ext3", "ext2", "xfs", "btrfs", "zfs", "apfs", "hfs"];

/// How a keyed-durable run was made durable, recorded with its results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DurabilityInfo {
    /// The data directory's filesystem type, or `unknown`.
    pub filesystem: String,
    /// The SQLite `synchronous` mode on each write path.
    pub synchronous: String,
    /// `PRAGMA fullfsync` inside a keyed commit (macOS only).
    pub fullfsync: bool,
    /// `PRAGMA checkpoint_fullfsync` on writable connections (macOS only).
    pub checkpoint_fullfsync: bool,
    /// Whether the filesystem is a disk, so the numbers include real fsyncs.
    pub durability_measured: bool,
}

impl DurabilityInfo {
    /// The record for a run on `filesystem`, with this build's pragmas.
    #[must_use]
    pub fn for_filesystem(filesystem: &str) -> Self {
        let macos = cfg!(target_os = "macos");
        Self {
            filesystem: filesystem.to_string(),
            synchronous: "FULL for keyed commits, NORMAL otherwise".to_string(),
            fullfsync: macos,
            checkpoint_fullfsync: macos,
            durability_measured: durability_measured(filesystem),
        }
    }

    /// The record for a run whose data lives under `dir`.
    #[must_use]
    pub fn for_dir(dir: &Path) -> Self {
        Self::for_filesystem(&filesystem_of(dir))
    }
}

/// Whether a write on `filesystem` measures durability.
#[must_use]
pub fn durability_measured(filesystem: &str) -> bool {
    DISK_FILESYSTEMS.contains(&filesystem)
}

/// The filesystem type of the mount holding `dir`, or `unknown`.
#[must_use]
pub fn filesystem_of(dir: &Path) -> String {
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let found = if cfg!(target_os = "linux") {
        std::fs::read_to_string("/proc/self/mountinfo")
            .ok()
            .and_then(|table| fs_from_mountinfo(&table, &dir))
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("/sbin/mount")
            .output()
            .ok()
            .filter(|output| output.status.success())
            .and_then(|output| fs_from_bsd_mount(&String::from_utf8_lossy(&output.stdout), &dir))
    } else {
        None
    };
    found.unwrap_or_else(|| "unknown".to_string())
}

/// The filesystem type for `path` from a Linux `/proc/self/mountinfo` table.
///
/// Each line is `id parent major:minor root mount-point options [optional
/// fields] - fstype source super-options`, with a space in the mount point
/// written as `\040`.
#[must_use]
pub fn fs_from_mountinfo(table: &str, path: &Path) -> Option<String> {
    let mounts = table.lines().filter_map(|line| {
        let mut fields = line.split(' ');
        let mount_point = unescape_octal(fields.nth(4)?);
        let fstype = fields.skip_while(|field| *field != "-").nth(1)?;
        Some((mount_point, fstype.to_string()))
    });
    deepest_containing(mounts, path)
}

/// The filesystem type for `path` from BSD `mount` output, whose lines read
/// `device on /mount point (fstype, option, ...)`.
#[must_use]
pub fn fs_from_bsd_mount(output: &str, path: &Path) -> Option<String> {
    let mounts = output.lines().filter_map(|line| {
        let (_, rest) = line.split_once(" on ")?;
        let (mount_point, options) = rest.rsplit_once(" (")?;
        let fstype = options.split([',', ')']).next()?.trim();
        Some((mount_point.to_string(), fstype.to_string()))
    });
    deepest_containing(mounts, path)
}

/// The type of the deepest mount point that contains `path`. `starts_with`
/// compares whole components, so `/tmpfoo` is not under `/tmp`.
fn deepest_containing(
    mounts: impl Iterator<Item = (String, String)>,
    path: &Path,
) -> Option<String> {
    mounts
        .filter(|(mount_point, _)| path.starts_with(mount_point))
        .max_by_key(|(mount_point, _)| {
            Path::new(mount_point)
                .components()
                .filter(|c| matches!(c, Component::Normal(_)))
                .count()
        })
        .map(|(_, fstype)| fstype)
}

/// Decode the `\ooo` octal escapes the kernel writes in mountinfo paths.
fn unescape_octal(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if let Some(value) = field
                .get(i + 1..i + 4)
                .and_then(|digits| u8::from_str_radix(digits, 8).ok())
            {
                out.push(value);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
