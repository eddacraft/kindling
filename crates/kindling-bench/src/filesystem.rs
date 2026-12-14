//! Which filesystem a benchmark's data directory is on, and whether a keyed
//! durable write there measures real durability (KINTEG-015e).
//!
//! The crate forbids `unsafe`, so this reads the mount table instead of
//! calling `statfs`: `/proc/self/mountinfo` on Linux and `mount` output on
//! macOS. Either way the directory's filesystem is the mount visible at its
//! path: on Linux found by walking the mount tree from the root, on macOS
//! from the order the mounts were made.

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
///
/// A `dir` that cannot be canonicalized (missing, unreadable) is `unknown`.
/// The mount lookups compare path components as written, so looking up the
/// raw path would treat `/mnt/ext4/../tmpfs/run` as under `/mnt/ext4`.
#[must_use]
pub fn filesystem_of(dir: &Path) -> String {
    let Ok(dir) = std::fs::canonicalize(dir) else {
        return "unknown".to_string();
    };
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
///
/// The answer is the mount visible at `path`, not the deepest mount point
/// that contains it: a mount is hidden once another is mounted over it or
/// over one of its ancestors. The walk starts at the process root, the
/// bottom mount at `/`; like the kernel's own lookup, it does not climb a
/// mount stacked on the root (that is reached only after a `chroot`). Each
/// further prefix of `path` moves to the mount attached there to the mount
/// currently visible (its `parent` field), then to the top of any stack on
/// that point. A mount whose parent is no longer visible is skipped.
///
/// `path` must be absolute. A relative path, a table with no root mount, or
/// a table with any line that does not parse gives `None`, so an unreadable
/// table never qualifies a result.
#[must_use]
pub fn fs_from_mountinfo(table: &str, path: &Path) -> Option<String> {
    if !path.is_absolute() {
        return None;
    }
    let mounts = table
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(MountInfoEntry::parse)
        .collect::<Option<Vec<_>>>()?;
    let mut visible = visible_root(&mounts)?;
    let prefixes: Vec<&Path> = path.ancestors().collect();
    for prefix in prefixes.into_iter().rev().skip(1) {
        if let Some(child) = mount_on(&mounts, mounts[visible].id, prefix) {
            visible = top_of_stack(&mounts, child, prefix);
        }
    }
    Some(mounts[visible].fstype.clone())
}

/// One parsed line of `/proc/self/mountinfo`.
struct MountInfoEntry {
    id: u64,
    parent: u64,
    mount_point: String,
    fstype: String,
}

impl MountInfoEntry {
    fn parse(line: &str) -> Option<Self> {
        let mut fields = line.split(' ');
        let id = fields.next()?.parse().ok()?;
        let parent = fields.next()?.parse().ok()?;
        // Skip major:minor and root.
        let mount_point = unescape_octal(fields.nth(2)?);
        let fstype = fields.skip_while(|field| *field != "-").nth(1)?;
        Some(Self {
            id,
            parent,
            mount_point,
            fstype: fstype.to_string(),
        })
    }

    fn is_at(&self, point: &Path) -> bool {
        Path::new(&self.mount_point) == point
    }
}

/// The index of the process root, the bottom mount at `/`: one whose parent
/// is not in the table (the kernel omits mounts outside the process's root).
/// The last such line wins if there are several.
fn visible_root(mounts: &[MountInfoEntry]) -> Option<usize> {
    let root = Path::new("/");
    mounts.iter().rposition(|mount| {
        mount.is_at(root)
            && !mounts
                .iter()
                .any(|other| other.id == mount.parent && other.id != mount.id)
    })
}

/// The index of a mount at `point` whose parent is `parent`. When more than
/// one matches, the later line, the more recent mount, wins.
fn mount_on(mounts: &[MountInfoEntry], parent: u64, point: &Path) -> Option<usize> {
    mounts
        .iter()
        .rposition(|mount| mount.parent == parent && mount.id != parent && mount.is_at(point))
}

/// The topmost mount stacked on `bottom` at `point`. The walk is bounded by
/// the table length, so a malformed table with a parent cycle still ends.
fn top_of_stack(mounts: &[MountInfoEntry], bottom: usize, point: &Path) -> usize {
    let mut top = bottom;
    for _ in 0..mounts.len() {
        match mount_on(mounts, mounts[top].id, point) {
            Some(next) => top = next,
            None => break,
        }
    }
    top
}

/// The filesystem type for `path` from BSD `mount` output, whose lines read
/// `device on /mount point (fstype, option, ...)`.
///
/// The answer is the mount visible at `path`. The output has no parent
/// links, but it lists mounts in mount order: `mount` reads `getfsstat`,
/// which walks the kernel's mount list, and each new mount joins the end of
/// that list. So a mount is hidden when a later line's mount point is the
/// same as, or an ancestor of, its own: the later mount was made over it or
/// over a directory above it. A mount made later beneath the covering mount
/// comes after it and stays visible. A later mount on `/` covers everything
/// before it, because XNU moves the root to the new mount. Union mounts,
/// which let lookups fall through to the mount below, are not modelled.
/// Nor is a root switched onto a disk image (Recovery, installers): XNU
/// then leaves the new `/` after the mounts it kept, so they read as
/// covered. A benchmark host does not boot that way.
/// The answer is the deepest visible mount point that contains `path`.
///
/// A path under no listed mount (such as a relative path), or output with
/// any non-blank line that does not parse, gives `None`: skipping a
/// malformed covering line would expose the mount under it.
#[must_use]
pub fn fs_from_bsd_mount(output: &str, path: &Path) -> Option<String> {
    let mounts = output
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let (_, rest) = line.split_once(" on ")?;
            let (mount_point, options) = rest.rsplit_once(" (")?;
            let fstype = options.split([',', ')']).next()?.trim();
            Some((mount_point, fstype))
        })
        .collect::<Option<Vec<_>>>()?;
    let visible = mounts.iter().enumerate().filter(|(i, (mount_point, _))| {
        !mounts[i + 1..]
            .iter()
            .any(|(later, _)| Path::new(mount_point).starts_with(later))
    });
    deepest_containing(visible.map(|(_, mount)| *mount), path)
}

/// The type of the deepest mount point that contains `path`. `starts_with`
/// compares whole components, so `/tmpfoo` is not under `/tmp`.
fn deepest_containing<'a>(
    mounts: impl Iterator<Item = (&'a str, &'a str)>,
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
        .map(|(_, fstype)| fstype.to_string())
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
