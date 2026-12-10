#!/usr/bin/env python3
"""Trusted controller for the manual APFS benchmark report workflow.

Subcommands are invoked by .github/workflows/apfs-benchmark.yml from a
checkout of the workflow revision. Candidate source is data only: it is
fetched without credentials into an isolated runner directory and never
provides this controller. The report subcommand runs in a separate job on a
fresh runner, so candidate-controlled files cannot replace validation or
reporting code.

Candidate build and benchmark output is redirected to regular files. It is
never printed to the Actions log and is never written to GITHUB_ENV,
GITHUB_OUTPUT, GITHUB_STEP_SUMMARY, or PATH. Raw artifacts are untrusted
evidence; the report job emits only fixed labels, validated 40-hex SHAs and
validated finite numbers to the step summary.
"""

import argparse
import json
import math
import os
import pathlib
import plistlib
import re
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time

SHA_RE = re.compile(r"[0-9a-f]{40}")
REPOSITORY_RE = re.compile(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+")
METRIC_NAME_RE = re.compile(r"[a-z0-9][a-z0-9-]{0,80}")
EXIT_RE = re.compile(r"(?:0|[1-9][0-9]{0,2})")

SCHEMA_VERSION = 1
EXPECTED_RUNS = 5
PROFILE_NAME = "standard"
KEYED_GROUP = "keyed-durable"
SYNCHRONOUS = "FULL for keyed commits, NORMAL otherwise"
P95_BUDGET_US = 1_000.0
GATE_METRICS = ("ordinary-append-mixed", "keyed-append-replay")
REQUIRED_METRICS = frozenset(
    {
        "ordinary-append-mixed",
        "keyed-append-mixed",
        "keyed-append-replay",
        "keyed-append-durable-1ps",
        "keyed-append-durable-5ps",
        "keyed-append-durable-20ps",
        "keyed-append-durable-50ps",
        "keyed-append-durable-saturated",
        "keyed-append-durable-open-loop-50ps",
    }
)
PROFILE_INTEGER_FIELDS = (
    "coldStarts",
    "warmupOperations",
    "writeOperations",
    "seedObservations",
    "readRepetitions",
    "pageLimit",
    "concurrentWriters",
    "writesPerTask",
    "spoolOperations",
    "keyedWindowMs",
    "keyedReplays",
    "keyedSaturatedOperations",
)
LATENCY_NUMBER_FIELDS = (
    "minUs",
    "meanUs",
    "p50Us",
    "p95Us",
    "p99Us",
    "maxUs",
    "operationsPerSecond",
)
RESOURCE_NUMBER_FIELDS = (
    "rssStartMib",
    "rssEndMib",
    "peakRssMib",
    "rssGrowthMib",
    "peakRssOverStartMib",
    "cpuCores",
    "readBytes",
    "writeBytes",
    "logicalReadBytes",
    "logicalWriteBytes",
)
RESOURCE_INTEGER_FIELDS = (
    "threadsStart",
    "peakThreads",
    "peakThreadsOverStart",
    "fileDescriptorsStart",
    "peakFileDescriptors",
    "peakFileDescriptorsOverStart",
)

PRE_FILES = (
    "provenance.json",
    "filesystem.json",
    "host.json",
    "toolchain.json",
    "toolchain-provision.json",
    "isolation.json",
    "command.json",
    "candidate-head.txt",
    "candidate-status.txt",
    "fetch.stdout.log",
    "fetch.stderr.log",
)
BUILD_FILES = (
    "build.exit",
    "build.stdout.log",
    "build.stderr.log",
    "candidate-head.txt",
    "candidate-status.txt",
    "isolation.json",
)
RAW_FILES = (
    "benchmark.exit",
    "benchmark.stdout.json",
    "benchmark.stderr.log",
    "benchmark.filesystem.json",
    "benchmark.command.json",
    "isolation.json",
)


class Failure(Exception):
    """A bounded, display-safe failure with fixed messages."""

    def __init__(self, errors):
        if isinstance(errors, str):
            errors = [errors]
        self.errors = list(errors)
        super().__init__("; ".join(self.errors))


def is_int(value):
    return isinstance(value, int) and not isinstance(value, bool)


def is_number(value):
    if not isinstance(value, (int, float)) or isinstance(value, bool):
        return False
    try:
        return math.isfinite(value)
    except OverflowError:
        # A JSON integer too large for a float is not a latency measurement.
        return False


def median(values):
    ordered = sorted(values)
    middle = len(ordered) // 2
    if len(ordered) % 2:
        return ordered[middle]
    return (ordered[middle - 1] + ordered[middle]) / 2.0


def safe_text(value, limit=200):
    """Bounded text for report artifacts; never used for step summaries."""
    if not isinstance(value, str):
        return ""
    if "$(" in value or any(
        marker in value
        for marker in ("`", "::", ">>", "<<", "|", ";", "&&", "||", "<", ">")
    ) or any(ord(char) < 0x20 and char != "\t" for char in value):
        return "[unsafe text removed]"
    cleaned = []
    for char in value:
        if char == "\t" or ord(char) == 0x7F:
            cleaned.append(" ")
        elif ord(char) > 0x7E:
            cleaned.append("?")
        else:
            cleaned.append(char)
    return "".join(cleaned)[:limit]


def _object(value, where, errors):
    if not isinstance(value, dict):
        errors.append(f"{where}: expected an object")
        return {}
    return value


def _array(value, where, errors):
    if not isinstance(value, list):
        errors.append(f"{where}: expected an array")
        return []
    return value


def _string(value, where, errors):
    if not isinstance(value, str):
        errors.append(f"{where}: expected a string")
        return None
    return value


def _integer(value, where, errors, minimum=0):
    if not is_int(value) or value < minimum:
        errors.append(f"{where}: expected an integer >= {minimum}")
        return None
    return value


def _number(value, where, errors, minimum=0.0):
    if not is_number(value) or value < minimum:
        errors.append(f"{where}: expected a finite number >= {minimum}")
        return None
    return float(value)


def _boolean(value, where, errors):
    if not isinstance(value, bool):
        errors.append(f"{where}: expected a boolean")
        return None
    return value


def _open_regular_read(path, max_bytes):
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
    descriptor = os.open(path, flags)
    try:
        info = os.fstat(descriptor)
        if not stat.S_ISREG(info.st_mode):
            raise OSError("not a regular file")
        if info.st_size > max_bytes:
            raise OSError("file is too large")
        return os.fdopen(descriptor, "rb")
    except Exception:
        os.close(descriptor)
        raise


def read_bytes(path, label, max_bytes=64 * 1024 * 1024):
    try:
        with _open_regular_read(path, max_bytes) as handle:
            return handle.read()
    except (OSError, ValueError):
        raise Failure(f"{label}: missing, not a regular file, or too large")


def _reject_json_constant(value):
    raise ValueError(f"non-finite JSON number: {value}")


def read_json(path, label, max_bytes=64 * 1024 * 1024):
    raw = read_bytes(path, label, max_bytes)
    try:
        return json.loads(raw.decode("utf-8"), parse_constant=_reject_json_constant)
    except (UnicodeDecodeError, ValueError, json.JSONDecodeError):
        raise Failure(f"{label}: malformed JSON")


def read_small_text(path, label, limit=4096):
    raw = read_bytes(path, label, max_bytes=limit)
    try:
        return raw.decode("utf-8")
    except UnicodeDecodeError:
        raise Failure(f"{label}: not UTF-8 text")


def write_json(path, value):
    path = pathlib.Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    encoded = json.dumps(value, indent=2, sort_keys=True, allow_nan=False) + "\n"
    flags = os.O_WRONLY | os.O_CREAT | os.O_TRUNC | getattr(os, "O_NOFOLLOW", 0)
    descriptor = os.open(path, flags, 0o600)
    with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
        handle.write(encoded)


def write_text(path, text):
    path = pathlib.Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    flags = os.O_WRONLY | os.O_CREAT | os.O_TRUNC | getattr(os, "O_NOFOLLOW", 0)
    descriptor = os.open(path, flags, 0o600)
    with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
        handle.write(text)


def write_bytes(path, data):
    path = pathlib.Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    flags = os.O_WRONLY | os.O_CREAT | os.O_TRUNC | getattr(os, "O_NOFOLLOW", 0)
    descriptor = os.open(path, flags, 0o600)
    with os.fdopen(descriptor, "wb") as handle:
        handle.write(data)


def parse_exit(path, label):
    text = read_small_text(path, label, limit=128).strip()
    if EXIT_RE.fullmatch(text) and int(text) <= 255:
        return int(text)
    if text in {"not-run", "not-run-build-failed", "not-run-filesystem", "timeout", "internal-error", "candidate-mismatch"}:
        return text
    raise Failure(f"{label}: invalid exit status")


def _runner_home_roots():
    home = pathlib.Path.home()
    roots = {home, pathlib.Path(os.path.realpath(home))}
    return [root for root in roots if str(root) not in {"", os.sep}]


def _path_is_within(path, roots):
    path = pathlib.Path(path)
    for root in roots:
        try:
            path.relative_to(root)
            return True
        except ValueError:
            continue
    return False


def _has_symlink_component(path, base=None):
    """Reject symlinked path components while allowing APFS firmlinks.

    realpath() resolves firmlinks as well as symlinks, so comparing it with the
    lexical path rejects valid Data-volume paths on modern macOS. lstat() does
    not treat a firmlink as a symlink, so checking each component preserves the
    symlink-safety property without assuming the path's real path is identical.

    When base is supplied, only components below that already-validated root
    are checked. This avoids rejecting trusted system firmlinks or symlinks in
    the ancestors of a temporary directory.
    """
    path = pathlib.Path(os.path.abspath(path))
    if base is not None:
        base = pathlib.Path(os.path.abspath(base))
        if base.is_symlink():
            return True
        try:
            relative = path.relative_to(base)
        except ValueError:
            return True
        current = base
        for part in relative.parts:
            current = current / part
            if current.is_symlink():
                return True
        return False
    current = pathlib.Path(path.anchor)
    for part in path.parts[1:]:
        current = current / part
        if current.is_symlink():
            return True
    return False


def _ensure_candidate_directory(path, mode, base=None):
    """Create or validate a candidate directory without following symlinks."""
    path = pathlib.Path(path)
    if _has_symlink_component(path, base=base):
        raise Failure("candidate directory path contains a symlink")
    try:
        path.mkdir(parents=True, exist_ok=True)
        if not path.is_dir():
            raise Failure("candidate directory is not a real directory")
        os.chmod(path, mode)
    except OSError:
        raise Failure("candidate directory is not accessible")


def _inside_untraversable_runner_home(path):
    for root in _runner_home_roots():
        if not _path_is_within(path, [root]):
            continue
        try:
            mode = os.stat(root).st_mode
        except OSError:
            continue
        if not mode & 0o001:
            return True
    return False


def prepare_work_dir(work_dir):
    """Create a fresh world-traversable work root outside the runner home.

    GitHub-hosted macOS runner homes are mode 0700, so the unprivileged
    candidate cannot reach anything below ~/work or the runner's cargo and
    rustup homes. The work root is 0711: the candidate can traverse to its
    explicitly writable children but cannot enumerate or replace siblings.
    """
    work_dir = pathlib.Path(os.path.abspath(work_dir))
    absolute = work_dir.absolute()
    if _inside_untraversable_runner_home(absolute):
        raise Failure("work directory must not be inside the runner home")
    if work_dir.is_symlink() or work_dir.exists():
        raise Failure("work directory already exists")
    if not work_dir.parent.is_dir():
        raise Failure("work directory parent is missing")
    if _has_symlink_component(work_dir, base=work_dir.parent):
        raise Failure("work directory path contains a symlink")
    try:
        work_dir.mkdir(mode=0o711)
        os.chmod(work_dir, 0o711)
    except OSError:
        raise Failure("could not create the work directory")
    if _has_symlink_component(work_dir, base=work_dir.parent):
        raise Failure("work directory path contains a symlink")
    return work_dir


def ensure_work_dir(work_dir):
    """Fail closed unless the prepared work root is still runner-owned."""
    work_dir = pathlib.Path(os.path.abspath(work_dir))
    try:
        info = os.lstat(work_dir)
    except OSError:
        raise Failure("work directory is missing")
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISDIR(info.st_mode):
        raise Failure("work directory is missing or is a symlink")
    if info.st_mode & 0o022:
        raise Failure("work directory is writable by group or other users")
    if info.st_uid != os.getuid():
        raise Failure("work directory is not owned by the runner user")
    if _has_symlink_component(work_dir, base=work_dir.parent):
        raise Failure("work directory path contains a symlink")
    return work_dir


def toolchain_sysroot():
    """Locate the runner-installed toolchain through its rustc proxy."""
    rustc = shutil.which("rustc")
    if not rustc:
        raise Failure("rustc is not available on the runner")
    try:
        completed = subprocess.run(
            [rustc, "--print", "sysroot"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
            timeout=60,
        )
    except (OSError, subprocess.TimeoutExpired):
        raise Failure("could not locate the installed Rust toolchain")
    if completed.returncode != 0:
        raise Failure("could not locate the installed Rust toolchain")
    text = _probe_output(completed.stdout).strip()
    if not text:
        raise Failure("could not locate the installed Rust toolchain")
    return pathlib.Path(text)


def _verify_read_only_toolchain(root):
    root = pathlib.Path(root)
    if root.is_symlink() or not root.is_dir():
        raise Failure("isolated toolchain is missing or is a symlink")
    for name in ("cargo", "rustc"):
        if not (root / "bin" / name).is_file():
            raise Failure("isolated toolchain is incomplete")
    try:
        for current, directories, files in os.walk(root, followlinks=False):
            for name in list(directories) + files:
                path = pathlib.Path(current) / name
                info = os.lstat(path)
                if stat.S_ISLNK(info.st_mode):
                    raise Failure("isolated toolchain contains a symlink")
                if info.st_mode & 0o022:
                    raise Failure("isolated toolchain is writable")
        if root.stat().st_mode & 0o022:
            raise Failure("isolated toolchain is writable")
    except OSError:
        raise Failure("isolated toolchain is not readable")


def prepare_toolchain(work_dir, source_sysroot=None):
    """Copy the runner toolchain into a read-only candidate-visible tree.

    The source is the toolchain the trusted workflow installed. The
    candidate receives only the copy, which is owned by the runner and has
    no group/other write bits; it never reads the runner's cargo/rustup
    home.
    """
    work_dir = pathlib.Path(os.path.abspath(work_dir))
    destination = work_dir / "toolchain"
    if destination.exists() or destination.is_symlink():
        _verify_read_only_toolchain(destination)
        return {
            "toolchainDir": str(destination),
            "cargo": str(destination / "bin" / "cargo"),
            "rustc": str(destination / "bin" / "rustc"),
            "reused": True,
        }
    source = pathlib.Path(source_sysroot) if source_sysroot else toolchain_sysroot()
    source = pathlib.Path(os.path.realpath(source))
    if not source.is_dir():
        raise Failure("installed Rust toolchain is missing")
    for name in ("cargo", "rustc"):
        if not (source / "bin" / name).is_file():
            raise Failure("installed Rust toolchain is incomplete")
    try:
        staging = pathlib.Path(
            tempfile.mkdtemp(prefix=".toolchain-", dir=work_dir)
        )
    except OSError:
        raise Failure("could not prepare the isolated Rust toolchain")
    copied = staging / "toolchain"
    try:
        shutil.copytree(source, copied, symlinks=False, copy_function=shutil.copyfile)
        for current, directories, files in os.walk(copied, followlinks=False):
            for name in list(directories) + files:
                if (pathlib.Path(current) / name).is_symlink():
                    raise Failure("isolated toolchain contains a symlink")
        for current, directories, files in os.walk(copied, followlinks=False):
            for name in directories:
                os.chmod(pathlib.Path(current) / name, 0o755)
            for name in files:
                path = pathlib.Path(current) / name
                relative = path.relative_to(copied)
                source_mode = os.lstat(source / relative).st_mode
                mode = 0o755 if source_mode & 0o111 else 0o644
                os.chmod(path, mode)
        os.chmod(copied, 0o755)
        _verify_read_only_toolchain(copied)
        os.rename(copied, destination)
    except Failure:
        shutil.rmtree(staging, ignore_errors=True)
        raise
    except OSError:
        shutil.rmtree(staging, ignore_errors=True)
        raise Failure("could not prepare the isolated Rust toolchain")
    shutil.rmtree(staging, ignore_errors=True)
    _verify_read_only_toolchain(destination)
    return {
        "sourceSysroot": str(source),
        "toolchainDir": str(destination),
        "cargo": str(destination / "bin" / "cargo"),
        "rustc": str(destination / "bin" / "rustc"),
        "reused": False,
    }


def minimal_env(work_dir):
    """Environment without Actions, cloud, user credentials, or runner-home paths.

    The candidate runs as `nobody`. GitHub-hosted macOS runner homes are
    mode 0700, so PATH and the toolchain must not point at the runner's
    cargo/rustup homes. The candidate uses the read-only toolchain copy in
    the world-traversable work directory instead.
    """
    work_dir = pathlib.Path(os.path.abspath(work_dir))
    home = work_dir / "home"
    cargo_home = work_dir / "cargo-home"
    rustup_home = work_dir / "rustup-home"
    tmp = work_dir / "tmp"
    target = work_dir / "target"
    for directory in (home, cargo_home, tmp, target):
        # The candidate runs as an unprivileged user and owns only these
        # writable directories, never the runner command-file directory.
        _ensure_candidate_directory(directory, 0o777, base=work_dir)
    _ensure_candidate_directory(rustup_home, 0o755, base=work_dir)
    toolchain_dir = work_dir / "toolchain"
    toolchain_bin = toolchain_dir / "bin"
    original_home = pathlib.Path.home()
    original_cargo_home = pathlib.Path(
        os.environ.get("CARGO_HOME", str(original_home / ".cargo"))
    )
    original_rustup_home = pathlib.Path(
        os.environ.get("RUSTUP_HOME", str(original_home / ".rustup"))
    )
    excluded = _runner_home_roots() + [original_cargo_home, original_rustup_home]
    entries = [str(toolchain_bin)]
    for entry in os.environ.get(
        "PATH", "/usr/bin:/bin:/usr/sbin:/sbin"
    ).split(":"):
        if not entry or not entry.startswith("/"):
            continue
        if entry in entries:
            continue
        if _path_is_within(pathlib.Path(os.path.abspath(entry)), excluded):
            continue
        entries.append(entry)
    for entry in ("/usr/bin", "/bin", "/usr/sbin", "/sbin"):
        if entry not in entries:
            entries.append(entry)
    return {
        "PATH": ":".join(entries),
        "HOME": str(home),
        "USER": "runner",
        "LOGNAME": "runner",
        "LANG": "C",
        "LC_ALL": "C",
        "TMPDIR": str(tmp),
        "CARGO_HOME": str(cargo_home),
        "CARGO_TARGET_DIR": str(target),
        "CARGO_TERM_COLOR": "never",
        "RUSTUP_AUTO_INSTALL": "0",
        "RUSTUP_NO_UPDATE_CHECK": "1",
        "RUSTUP_HOME": str(rustup_home),
        "TOOLCHAIN_DIR": str(toolchain_dir),
        "TOOLCHAIN_BIN": str(toolchain_bin),
        "RUSTC": str(toolchain_bin / "rustc"),
        "WORK_DIR": str(work_dir),
        "GIT_CONFIG_GLOBAL": "/dev/null",
        "GIT_CONFIG_SYSTEM": "/dev/null",
        "GIT_TERMINAL_PROMPT": "0",
    }


CANDIDATE_USER = "nobody"


def _probe_output(value, limit=4096):
    if not isinstance(value, (bytes, str)):
        return ""
    if isinstance(value, bytes):
        value = value.decode("utf-8", "replace")
    return value[:limit]


def _path_probe(path):
    path = pathlib.Path(path)
    result = {"path": str(path)}
    try:
        info = os.lstat(path)
    except OSError as error:
        result["error"] = str(error)
        return result
    result.update(
        {
            "exists": True,
            "isSymlink": stat.S_ISLNK(info.st_mode),
            "isDirectory": stat.S_ISDIR(info.st_mode),
            "mode": format(stat.S_IMODE(info.st_mode), "04o"),
            "uid": info.st_uid,
            "gid": info.st_gid,
            "realpath": os.path.realpath(path),
        }
    )
    return result


def _run_isolation_probe(name, argv, cwd, timeout=60):
    result = {"name": name, "argv": list(argv)}
    try:
        completed = subprocess.run(
            argv,
            cwd=str(cwd),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
            timeout=timeout,
        )
        result["exitCode"] = completed.returncode
        result["stdout"] = _probe_output(completed.stdout)
        result["stderr"] = _probe_output(completed.stderr)
    except subprocess.TimeoutExpired as error:
        result["timedOut"] = True
        result["stdout"] = _probe_output(error.stdout)
        result["stderr"] = _probe_output(error.stderr)
    except OSError as error:
        result["error"] = str(error)
    return result


def ensure_candidate_isolation(env, diagnostics_path=None):
    """Prove the untrusted candidate can run as an unprivileged user.

    The runner command files, controller checkout, Actions cache and runner
    process environment belong to the runner user. A different uid cannot
    write them, replace the controller, or read a runner process environment.
    Probe stdout/stderr and path metadata are retained at diagnostics_path,
    including when the probe fails.
    """
    diagnostics = {
        "schemaVersion": SCHEMA_VERSION,
        "candidateUser": CANDIDATE_USER,
        "ok": False,
        "paths": {},
        "probes": [],
    }
    probe_cwd = pathlib.Path(
        env.get("TOOLCHAIN_DIR")
        or env.get("TMPDIR")
        or env.get("WORK_DIR")
        or env.get("HOME")
        or "/tmp"
    )
    try:
        if sys.platform != "darwin":
            raise Failure("candidate isolation requires GitHub-hosted macOS")
        sudo = shutil.which("sudo")
        env_bin = shutil.which("env")
        if not sudo or not env_bin:
            raise Failure("candidate isolation needs sudo and env")
        for key in (
            "HOME",
            "CARGO_HOME",
            "RUSTUP_HOME",
            "TMPDIR",
            "CARGO_TARGET_DIR",
            "TOOLCHAIN_DIR",
            "TOOLCHAIN_BIN",
            "WORK_DIR",
        ):
            value = env.get(key)
            if value:
                diagnostics["paths"][key] = _path_probe(value)
        true_probe = _run_isolation_probe(
            "sudo-true",
            [
                sudo,
                "-n",
                "-u",
                CANDIDATE_USER,
                "--",
                env_bin,
                "-i",
                "PATH=/usr/bin:/bin",
                "/usr/bin/true",
            ],
            probe_cwd,
            timeout=30,
        )
        diagnostics["probes"].append(true_probe)
        if true_probe.get("exitCode") != 0:
            raise Failure("cannot run the candidate as an unprivileged user")
        for key in ("HOME", "CARGO_HOME", "TMPDIR", "CARGO_TARGET_DIR"):
            _ensure_candidate_directory(
                env[key], 0o777, base=env.get("WORK_DIR")
            )
        id_probe = _run_isolation_probe(
            "candidate-id",
            isolated_candidate_command(["/usr/bin/id"], env),
            probe_cwd,
            timeout=30,
        )
        diagnostics["probes"].append(id_probe)
        stat_paths = [
            env[key]
            for key in (
                "HOME",
                "CARGO_HOME",
                "RUSTUP_HOME",
                "TMPDIR",
                "CARGO_TARGET_DIR",
                "TOOLCHAIN_DIR",
                "WORK_DIR",
            )
            if env.get(key)
        ]
        path_probe = _run_isolation_probe(
            "candidate-paths",
            isolated_candidate_command(
                ["/usr/bin/stat", "-f", "%Sp %Su %Sg %N"] + stat_paths, env
            ),
            probe_cwd,
            timeout=30,
        )
        diagnostics["probes"].append(path_probe)
        if path_probe.get("exitCode") != 0:
            raise Failure("the candidate user cannot access the benchmark paths")
        for tool in ("cargo", "rustc"):
            probe = _run_isolation_probe(
                f"candidate-{tool}",
                isolated_candidate_command([tool, "--version"], env),
                probe_cwd,
            )
            diagnostics["probes"].append(probe)
            if probe.get("exitCode") != 0:
                raise Failure(f"the candidate user cannot run {tool}")
        diagnostics["ok"] = True
    except Failure as error:
        diagnostics["errors"] = list(error.errors)
        raise
    except Exception as error:
        diagnostics["errors"] = [
            f"isolation setup failed: {type(error).__name__}: {error}"
        ]
        raise
    finally:
        if diagnostics_path is not None:
            try:
                write_json(diagnostics_path, diagnostics)
            except OSError as error:
                # Diagnostics must never mask the isolation result.
                diagnostics["writeError"] = str(error)


def isolated_candidate_command(command, env):
    """Run a command as the unprivileged user with only the supplied env."""
    sudo = shutil.which("sudo")
    env_bin = shutil.which("env")
    if not sudo or not env_bin:
        raise Failure("candidate isolation needs sudo and env")
    child_env = dict(env)
    child_env["USER"] = CANDIDATE_USER
    child_env["LOGNAME"] = CANDIDATE_USER
    assignments = [f"{key}={value}" for key, value in child_env.items()]
    return [
        sudo,
        "-n",
        "-u",
        CANDIDATE_USER,
        "--",
        env_bin,
        "-i",
    ] + assignments + list(command)


def run_capture(
    command, cwd, env, stdout_path, stderr_path, timeout_seconds, isolated=False
):
    """Run an untrusted command with stdout/stderr in files, not the log."""
    if isolated:
        command = isolated_candidate_command(command, env)
    stdout_path = pathlib.Path(stdout_path)
    stderr_path = pathlib.Path(stderr_path)
    stdout_path.parent.mkdir(parents=True, exist_ok=True)
    stderr_path.parent.mkdir(parents=True, exist_ok=True)
    flags = os.O_WRONLY | os.O_CREAT | os.O_TRUNC | getattr(os, "O_NOFOLLOW", 0)
    out_fd = os.open(stdout_path, flags, 0o600)
    err_fd = os.open(stderr_path, flags, 0o600)
    process = None
    try:
        with os.fdopen(out_fd, "wb") as out, os.fdopen(err_fd, "wb") as err:
            process = subprocess.Popen(
                command,
                cwd=str(cwd),
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=out,
                stderr=err,
                close_fds=True,
                start_new_session=True,
            )
            try:
                code = process.wait(timeout=timeout_seconds)
            except subprocess.TimeoutExpired:
                _kill_process_group(process, isolated=isolated)
                return "timeout"
            _kill_process_group(process, isolated=isolated)
            if code < 0:
                return 128 + (-code)
            return code
    except OSError:
        if process is not None:
            _kill_process_group(process, isolated=isolated)
        return "internal-error"


def _kill_process_group(process, isolated=False):
    """Best-effort cleanup of children the candidate left behind."""
    if isolated:
        sudo = shutil.which("sudo")
        if sudo:
            try:
                subprocess.run(
                    [
                        sudo,
                        "-n",
                        "-u",
                        CANDIDATE_USER,
                        "--",
                        sys.executable,
                        "-c",
                        "import os, signal, sys; "
                        "os.killpg(int(sys.argv[1]), signal.SIGKILL)",
                        str(process.pid),
                    ],
                    cwd="/",
                    env={},
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    check=False,
                    timeout=30,
                )
            except (OSError, subprocess.TimeoutExpired):
                return
            return
    try:
        os.killpg(process.pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError, OSError):
        return


def stage_files(source_dir, destination_dir, names):
    """Copy only fixed regular files; never follow candidate-made symlinks."""
    source_dir = pathlib.Path(source_dir)
    destination_dir = pathlib.Path(destination_dir)
    if destination_dir.is_symlink():
        raise Failure("staging destination is a symlink")
    if destination_dir.exists():
        shutil.rmtree(destination_dir)
    destination_dir.mkdir(parents=True)
    os.chmod(destination_dir, 0o700)
    for name in names:
        source = source_dir / name
        if not source.exists():
            continue
        try:
            data = read_bytes(source, name)
        except Failure:
            # A candidate-made symlink or non-regular output is not copied.
            continue
        write_bytes(destination_dir / name, data)


def cargo_path(env=None):
    if env is not None:
        toolchain_bin = env.get("TOOLCHAIN_BIN")
        cargo = pathlib.Path(toolchain_bin) / "cargo" if toolchain_bin else None
        if cargo is None or not cargo.is_file():
            raise Failure("cargo is not available on the runner")
        return str(cargo)
    found = shutil.which("cargo")
    if not found:
        raise Failure("cargo is not available on the runner")
    return found


def build_command(cargo):
    return [
        cargo,
        "build",
        "--locked",
        "--release",
        "-p",
        "kindling-bench",
        "--bin",
        "kindling-bench",
    ]


def benchmark_command(cargo, data_dir):
    return [
        cargo,
        "run",
        "--locked",
        "--release",
        "-p",
        "kindling-bench",
        "--bin",
        "kindling-bench",
        "--",
        "--profile",
        PROFILE_NAME,
        "--only-group",
        KEYED_GROUP,
        "--runs",
        str(EXPECTED_RUNS),
        "--data-dir",
        str(data_dir),
        "--pretty",
    ]


def _run_system_command(argv, timeout=30):
    try:
        result = subprocess.run(
            argv,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env={"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "LC_ALL": "C"},
            check=False,
            timeout=timeout,
        )
        return result.returncode, result.stdout, result.stderr
    except (OSError, subprocess.TimeoutExpired) as error:
        return 127, b"", str(error).encode("utf-8", "replace")


def verify_apfs(data_dir, require_empty):
    """Verify the actual fresh directory is on APFS via df and diskutil."""
    data_dir = pathlib.Path(data_dir)
    evidence = {
        "schemaVersion": SCHEMA_VERSION,
        "dataDir": str(data_dir),
        "verified": False,
        "apfs": False,
        "fresh": False,
        "errors": [],
    }
    errors = evidence["errors"]
    if not data_dir.is_dir() or _has_symlink_component(
        data_dir, base=data_dir.parent
    ):
        errors.append("data directory is missing or is a symlink")
        return evidence
    resolved = pathlib.Path(os.path.realpath(data_dir))
    evidence["resolvedDataDir"] = str(resolved)
    fresh = not any(data_dir.iterdir())
    evidence["fresh"] = fresh
    if require_empty and not fresh:
        errors.append("data directory is not empty")
        return evidence

    df_code, df_out, df_err = _run_system_command(["/bin/df", "-P", str(resolved)])
    evidence["df"] = {
        "exitCode": df_code,
        "stdout": df_out.decode("utf-8", "replace"),
        "stderr": df_err.decode("utf-8", "replace"),
    }
    if df_code != 0:
        errors.append("df failed for the data directory")
        return evidence
    lines = df_out.decode("utf-8", "replace").splitlines()
    if len(lines) < 2:
        errors.append("df returned no filesystem row")
        return evidence
    fields = lines[-1].split(None, 5)
    if len(fields) < 6:
        errors.append("df returned a malformed filesystem row")
        return evidence
    device, df_mount = fields[0], fields[5]
    evidence["device"] = device
    evidence["dfMountPoint"] = df_mount
    if not device.startswith("/dev/"):
        errors.append("the data directory is not backed by a local device")
        return evidence

    info_code, info_out, info_err = _run_system_command(
        ["/usr/sbin/diskutil", "info", "-plist", device]
    )
    evidence["diskutil"] = {
        "exitCode": info_code,
        "stderr": info_err.decode("utf-8", "replace"),
    }
    if info_code != 0:
        errors.append("diskutil could not inspect the df device")
        return evidence
    try:
        info = plistlib.loads(info_out)
    except (ValueError, plistlib.InvalidFileException):
        errors.append("diskutil returned a malformed property list")
        return evidence
    personality = info.get("FilesystemPersonality")
    filesystem_type = info.get("FilesystemType")
    mount_point = info.get("MountPoint")
    evidence["filesystemPersonality"] = (
        personality if isinstance(personality, str) else None
    )
    evidence["filesystemType"] = (
        filesystem_type if isinstance(filesystem_type, str) else None
    )
    evidence["volumeName"] = info.get("VolumeName") if isinstance(info.get("VolumeName"), str) else None
    evidence["diskutilMountPoint"] = mount_point if isinstance(mount_point, str) else None
    is_apfs = (
        isinstance(personality, str)
        and personality.strip().upper() == "APFS"
    ) or (isinstance(filesystem_type, str) and filesystem_type.strip().lower() == "apfs")
    evidence["apfs"] = is_apfs
    if not is_apfs:
        errors.append("df/diskutil do not identify the data directory filesystem as APFS")
        return evidence
    if not isinstance(mount_point, str) or not mount_point:
        errors.append("diskutil reported no mount point")
        return evidence
    mount_real = pathlib.Path(os.path.realpath(mount_point))
    try:
        stat_device = os.stat(resolved).st_dev
        mount_stat_device = os.stat(mount_real).st_dev
    except OSError:
        errors.append("could not stat the data directory and mount point")
        return evidence
    evidence["statDevice"] = stat_device
    evidence["mountStatDevice"] = mount_stat_device
    try:
        contained = os.path.commonpath([str(resolved), str(mount_real)]) == str(
            mount_real
        )
    except ValueError:
        contained = False
    evidence["containedInMountPath"] = contained
    if stat_device != mount_stat_device:
        errors.append("the data directory and mount point are different devices")
        return evidence
    df_mount_real = pathlib.Path(os.path.realpath(df_mount))
    if df_mount_real != mount_real:
        try:
            df_mount_device = os.stat(df_mount_real).st_dev
        except OSError:
            errors.append("df and diskutil disagree on the mount point")
            return evidence
        if df_mount_device != mount_stat_device:
            errors.append("df and diskutil disagree on the mount point")
            return evidence
    evidence["verified"] = True
    return evidence


def collect_host():
    def text(argv):
        code, out, _ = _run_system_command(argv)
        return out.decode("utf-8", "replace").strip() if code == 0 else ""

    uname = os.uname()
    return {
        "platform": text(["/usr/bin/uname", "-a"]),
        "kernel": uname.release,
        "architecture": text(["/usr/bin/uname", "-m"]),
        "macosProductVersion": text(["/usr/bin/sw_vers", "-productVersion"]),
        "macosBuildVersion": text(["/usr/bin/sw_vers", "-buildVersion"]),
        "cpuModel": text(["/usr/sbin/sysctl", "-n", "machdep.cpu.brand_string"]),
        "logicalCpus": os.cpu_count(),
    }


def collect_toolchain(env):
    commands = {
        "cargoVersion": ["cargo", "--version"],
        "rustcVersion": ["rustc", "--version"],
        "cargoVersionVerbose": ["cargo", "--version", "--verbose"],
        "rustcVersionVerbose": ["rustc", "--version", "--verbose"],
        "pythonVersion": [sys.executable, "--version"],
    }
    result = {}
    for name, command in commands.items():
        try:
            completed = subprocess.run(
                command,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                env=env,
                check=False,
                timeout=60,
            )
            result[name] = completed.stdout.decode("utf-8", "replace").strip()
        except (OSError, subprocess.TimeoutExpired):
            result[name] = ""
    return result


def git_output(args, cwd, env):
    completed = subprocess.run(
        ["git"] + args,
        cwd=str(cwd),
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
        timeout=120,
    )
    return completed.returncode, completed.stdout, completed.stderr


def fetch_candidate(candidate_dir, repository, candidate_sha, env):
    candidate_dir = pathlib.Path(candidate_dir)
    if candidate_dir.exists():
        raise Failure("candidate directory already exists")
    candidate_dir.mkdir(parents=True)
    commands = [
        ["init", "--quiet"],
        ["remote", "add", "origin", f"https://github.com/{repository}.git"],
        ["fetch", "--quiet", "--depth", "1", "--no-tags", "origin", candidate_sha],
        ["checkout", "--quiet", "--detach", "FETCH_HEAD"],
    ]
    all_stdout = []
    all_stderr = []
    for args in commands:
        code, out, err = git_output(args, candidate_dir, env)
        all_stdout.append(out.decode("utf-8", "replace"))
        all_stderr.append(err.decode("utf-8", "replace"))
        if code != 0:
            raise Failure("unauthenticated candidate fetch failed")
    code, out, err = git_output(["rev-parse", "HEAD"], candidate_dir, env)
    head = out.decode("ascii", "replace").strip()
    if code != 0 or head != candidate_sha:
        raise Failure("candidate checkout HEAD does not equal the requested SHA")
    code, out, err = git_output(["status", "--porcelain"], candidate_dir, env)
    if code != 0 or out:
        raise Failure("candidate checkout is not clean")
    return "\n".join(all_stdout), "\n".join(all_stderr), head


def command_prepare(args):
    if not SHA_RE.fullmatch(args.candidate_sha):
        raise Failure("candidate_sha must be exactly 40 lowercase hex characters")
    if not SHA_RE.fullmatch(args.workflow_sha):
        raise Failure("workflow_sha must be exactly 40 lowercase hex characters")
    if not REPOSITORY_RE.fullmatch(args.repository):
        raise Failure("repository must be OWNER/REPO")
    work_dir = pathlib.Path(args.work_dir)
    pre_dir = pathlib.Path(args.pre_dir)
    controller_dir = pathlib.Path(args.controller_dir)
    data_dir = work_dir / "data"
    candidate_dir = work_dir / "candidate"
    prepare_work_dir(work_dir)
    ensure_work_dir(work_dir)
    pre_dir.mkdir(mode=0o700)
    os.chmod(pre_dir, 0o700)
    if data_dir.exists():
        raise Failure("fresh data directory path already exists")
    data_dir.mkdir(mode=0o777)
    os.chmod(data_dir, 0o777)
    try:
        toolchain_info = prepare_toolchain(work_dir)
    except Failure as error:
        write_json(
            pre_dir / "toolchain-provision.json",
            {"ok": False, "errors": list(error.errors)},
        )
        raise
    write_json(
        pre_dir / "toolchain-provision.json", {"ok": True, **toolchain_info}
    )
    env = minimal_env(work_dir)
    ensure_candidate_isolation(env, diagnostics_path=pre_dir / "isolation.json")

    evidence = verify_apfs(data_dir, require_empty=True)
    write_json(pre_dir / "filesystem.json", evidence)
    if not evidence["verified"]:
        raise Failure("fresh data directory is not verified APFS")

    code, out, _ = git_output(["rev-parse", "HEAD"], controller_dir, env)
    controller_head = out.decode("ascii", "replace").strip()
    if code != 0 or controller_head != args.workflow_sha:
        raise Failure("controller checkout does not match the workflow revision")

    try:
        fetch_stdout, fetch_stderr, candidate_head = fetch_candidate(
            candidate_dir, args.repository, args.candidate_sha, env
        )
    except Failure as error:
        write_text(pre_dir / "fetch.stderr.log", error.errors[0] + "\n")
        raise
    write_text(pre_dir / "fetch.stdout.log", fetch_stdout)
    write_text(pre_dir / "fetch.stderr.log", fetch_stderr)
    write_text(pre_dir / "candidate-head.txt", candidate_head + "\n")
    write_text(pre_dir / "candidate-status.txt", "")

    host = collect_host()
    toolchain = collect_toolchain(env)
    cargo = cargo_path(env)
    build = build_command(cargo)
    bench = benchmark_command(cargo, data_dir)
    write_json(pre_dir / "host.json", host)
    write_json(pre_dir / "toolchain.json", toolchain)
    write_json(
        pre_dir / "command.json",
        {"build": build, "benchmark": bench, "dataDir": str(data_dir)},
    )
    provenance = {
        "schemaVersion": SCHEMA_VERSION,
        "candidate": {
            "sha": args.candidate_sha,
            "head": candidate_head,
            "repository": args.repository,
            "source": "unauthenticated https git fetch of the exact SHA",
        },
        "workflow": {
            "sha": args.workflow_sha,
            "ref": args.workflow_ref,
            "repository": args.repository,
            "runId": args.run_id,
            "runAttempt": args.run_attempt,
        },
        "controller": {"head": controller_head},
        "dataDir": str(data_dir),
        "createdAtEpochMs": int(time.time() * 1000),
    }
    write_json(pre_dir / "provenance.json", provenance)
    print("prepared verified APFS data directory and exact candidate checkout")
    return 0


def _verify_candidate_checkout(
    candidate_dir, candidate_sha, env, destination, require_clean=True
):
    code, out, _ = git_output(["rev-parse", "HEAD"], candidate_dir, env)
    head = out.decode("ascii", "replace").strip()
    write_text(destination / "candidate-head.txt", head + "\n")
    if code != 0 or head != candidate_sha:
        write_text(destination / "candidate-status.txt", "head-mismatch\n")
        return False
    code, out, _ = git_output(["status", "--porcelain"], candidate_dir, env)
    write_text(destination / "candidate-status.txt", out.decode("utf-8", "replace"))
    if code != 0:
        return False
    if require_clean and out:
        return False
    return True


def command_execute_build(args):
    if not SHA_RE.fullmatch(args.candidate_sha):
        raise Failure("candidate_sha must be exactly 40 lowercase hex characters")
    work_dir = ensure_work_dir(pathlib.Path(args.work_dir))
    candidate_dir = work_dir / "candidate"
    capture_dir = pathlib.Path(args.capture_dir)
    out_dir = pathlib.Path(args.out_dir)
    capture_dir.mkdir(parents=True, exist_ok=True)
    os.chmod(capture_dir, 0o700)
    env = minimal_env(work_dir)
    try:
        ensure_candidate_isolation(
            env, diagnostics_path=capture_dir / "isolation.json"
        )
    except Failure:
        stage_files(capture_dir, out_dir, ("isolation.json",))
        raise
    if not _verify_candidate_checkout(
        candidate_dir, args.candidate_sha, env, capture_dir, require_clean=True
    ):
        write_text(capture_dir / "build.exit", "candidate-mismatch\n")
        write_text(capture_dir / "build.stdout.log", "")
        write_text(capture_dir / "build.stderr.log", "candidate checkout mismatch\n")
        stage_files(capture_dir, out_dir, BUILD_FILES)
        return 0
    try:
        cargo = cargo_path(env)
        command = build_command(cargo)
    except Failure:
        write_text(capture_dir / "build.exit", "internal-error\n")
        write_text(capture_dir / "build.stdout.log", "")
        write_text(capture_dir / "build.stderr.log", "cargo is unavailable\n")
        stage_files(capture_dir, out_dir, BUILD_FILES)
        return 0
    code = run_capture(
        command,
        candidate_dir,
        env,
        capture_dir / "build.stdout.log",
        capture_dir / "build.stderr.log",
        timeout_seconds=45 * 60,
        isolated=True,
    )
    write_text(capture_dir / "build.exit", f"{code}\n")
    stage_files(capture_dir, out_dir, BUILD_FILES)
    print(f"candidate build exit: {code}")
    return 0


def command_execute_benchmark(args):
    if not SHA_RE.fullmatch(args.candidate_sha):
        raise Failure("candidate_sha must be exactly 40 lowercase hex characters")
    work_dir = ensure_work_dir(pathlib.Path(args.work_dir))
    candidate_dir = work_dir / "candidate"
    capture_dir = pathlib.Path(args.capture_dir)
    out_dir = pathlib.Path(args.out_dir)
    capture_dir.mkdir(parents=True, exist_ok=True)
    os.chmod(capture_dir, 0o700)
    env = minimal_env(work_dir)
    build_exit = parse_exit(pathlib.Path(args.build_dir) / "build.exit", "build exit")
    if build_exit != 0:
        write_text(capture_dir / "benchmark.exit", "not-run-build-failed\n")
        write_text(capture_dir / "benchmark.stdout.json", "")
        write_text(capture_dir / "benchmark.stderr.log", "")
        stage_files(capture_dir, out_dir, RAW_FILES)
        return 0
    try:
        ensure_candidate_isolation(
            env, diagnostics_path=capture_dir / "isolation.json"
        )
    except Failure:
        stage_files(capture_dir, out_dir, ("isolation.json",))
        raise
    if not _verify_candidate_checkout(
        candidate_dir, args.candidate_sha, env, capture_dir, require_clean=True
    ):
        write_text(capture_dir / "benchmark.exit", "candidate-mismatch\n")
        write_text(capture_dir / "benchmark.stdout.json", "")
        write_text(capture_dir / "benchmark.stderr.log", "candidate checkout mismatch\n")
        stage_files(capture_dir, out_dir, RAW_FILES)
        return 0
    data_dir = pathlib.Path(args.data_dir)
    evidence = verify_apfs(data_dir, require_empty=True)
    write_json(capture_dir / "benchmark.filesystem.json", evidence)
    if not evidence["verified"]:
        write_text(capture_dir / "benchmark.exit", "not-run-filesystem\n")
        write_text(capture_dir / "benchmark.stdout.json", "")
        write_text(capture_dir / "benchmark.stderr.log", "APFS re-verification failed\n")
        stage_files(capture_dir, out_dir, RAW_FILES)
        return 0
    try:
        cargo = cargo_path(env)
        command = benchmark_command(cargo, data_dir)
    except Failure:
        write_text(capture_dir / "benchmark.exit", "internal-error\n")
        write_text(capture_dir / "benchmark.stdout.json", "")
        write_text(capture_dir / "benchmark.stderr.log", "cargo is unavailable\n")
        stage_files(capture_dir, out_dir, RAW_FILES)
        return 0
    write_json(
        capture_dir / "benchmark.command.json",
        {"benchmark": command, "dataDir": str(data_dir)},
    )
    code = run_capture(
        command,
        candidate_dir,
        env,
        capture_dir / "benchmark.stdout.json",
        capture_dir / "benchmark.stderr.log",
        timeout_seconds=60 * 60,
        isolated=True,
    )
    write_text(capture_dir / "benchmark.exit", f"{code}\n")
    stage_files(capture_dir, out_dir, RAW_FILES)
    print(f"candidate benchmark exit: {code}")
    return 0


def validate_benchmark_report(report, expected_runs=EXPECTED_RUNS):
    """Validate the current kindling-bench --runs JSON contract."""
    errors = []
    if not isinstance(report, dict):
        raise Failure("benchmark report: expected a JSON object")
    if report.get("schemaVersion") != SCHEMA_VERSION:
        errors.append("benchmark report: unsupported schemaVersion")
    generated = report.get("generatedAtEpochMs")
    if not is_int(generated) or generated < 0:
        errors.append("benchmark report: invalid generatedAtEpochMs")

    profile = _object(report.get("profile"), "profile", errors)
    if profile.get("name") != PROFILE_NAME:
        errors.append("profile.name: expected standard")
    for field in PROFILE_INTEGER_FIELDS:
        _integer(profile.get(field), f"profile.{field}", errors)

    system = _object(report.get("system"), "system", errors)
    if system.get("os") != "macos":
        errors.append("system.os: expected macos")
    architecture = system.get("architecture")
    if not isinstance(architecture, str) or architecture not in {"aarch64", "x86_64"}:
        errors.append("system.architecture: expected aarch64 or x86_64")
    logical_cpus = _integer(system.get("logicalCpus"), "system.logicalCpus", errors, 1)
    if system.get("releaseBuild") is not True:
        errors.append("system.releaseBuild: expected true")

    runs_raw = report.get("runs")
    if not isinstance(runs_raw, list):
        errors.append("runs: expected an array")
        runs_raw = []
    if len(runs_raw) != expected_runs:
        errors.append(f"runs: expected exactly {expected_runs} runs")

    safe_runs = []
    for index in range(expected_runs):
        where = f"runs[{index}]"
        run = _object(runs_raw[index] if index < len(runs_raw) else None, where, errors)
        if run.get("name") != KEYED_GROUP:
            errors.append(f"{where}.name: expected keyed-durable")
        _string(run.get("description"), f"{where}.description", errors)
        _integer(run.get("storageBytes"), f"{where}.storageBytes", errors)
        _integer(run.get("spoolBytes"), f"{where}.spoolBytes", errors)

        resources = _object(run.get("resources"), f"{where}.resources", errors)
        _string(resources.get("platform"), f"{where}.resources.platform", errors)
        _boolean(resources.get("available"), f"{where}.resources.available", errors)
        if resources.get("measurementScope") not in {"in-process", "isolated-child"}:
            errors.append(f"{where}.resources.measurementScope: unknown scope")
        for field in RESOURCE_NUMBER_FIELDS:
            value = resources.get(field)
            if value is not None:
                _number(value, f"{where}.resources.{field}", errors)
        for field in RESOURCE_INTEGER_FIELDS:
            value = resources.get(field)
            if value is not None:
                _integer(value, f"{where}.resources.{field}", errors)

        durability = _object(run.get("durability"), f"{where}.durability", errors)
        if durability.get("filesystem") != "apfs":
            errors.append(f"{where}.durability.filesystem: expected apfs")
        if durability.get("synchronous") != SYNCHRONOUS:
            errors.append(f"{where}.durability.synchronous: unexpected mode")
        if durability.get("fullfsync") is not True:
            errors.append(f"{where}.durability.fullfsync: expected true on macOS")
        if durability.get("checkpointFullfsync") is not True:
            errors.append(
                f"{where}.durability.checkpointFullfsync: expected true on macOS"
            )
        if durability.get("durabilityMeasured") is not True:
            errors.append(f"{where}.durability.durabilityMeasured: expected true")
        safe_durability = {
            "filesystem": "apfs",
            "synchronous": SYNCHRONOUS,
            "fullfsync": durability.get("fullfsync") is True,
            "checkpointFullfsync": durability.get("checkpointFullfsync") is True,
            "durabilityMeasured": durability.get("durabilityMeasured") is True,
        }

        metrics_raw = _array(run.get("metrics"), f"{where}.metrics", errors)
        metrics = {}
        for metric_index, metric_value in enumerate(metrics_raw):
            metric_where = f"{where}.metrics[{metric_index}]"
            metric = _object(metric_value, metric_where, errors)
            name = metric.get("name")
            if not isinstance(name, str) or not METRIC_NAME_RE.fullmatch(name):
                errors.append(f"{metric_where}.name: invalid metric name")
                continue
            if name in metrics:
                errors.append(f"{metric_where}.name: duplicate metric")
                continue
            operation_count = _integer(
                metric.get("operationCount"),
                f"{metric_where}.operationCount",
                errors,
            )
            rows = metric.get("rowsProcessed")
            if rows is not None:
                rows = _integer(rows, f"{metric_where}.rowsProcessed", errors)
            latency = _object(metric.get("latency"), f"{metric_where}.latency", errors)
            samples = _integer(
                latency.get("samples"), f"{metric_where}.latency.samples", errors
            )
            safe_latency = {"samples": samples}
            for field in LATENCY_NUMBER_FIELDS:
                value = _number(
                    latency.get(field), f"{metric_where}.latency.{field}", errors
                )
                if value is not None:
                    safe_latency[field] = value
            metrics[name] = {
                "operationCount": operation_count,
                "rowsProcessed": rows,
                "latency": safe_latency,
            }
        for name in sorted(REQUIRED_METRICS - set(metrics)):
            errors.append(f"{where}.metrics: missing {name}")
        for name in GATE_METRICS:
            metric = metrics.get(name)
            if metric and (metric["latency"].get("samples") or 0) <= 0:
                errors.append(f"{where}.metrics: {name} has no samples")

        safe_run = {
            "index": index + 1,
            "durability": safe_durability,
            "metrics": metrics,
        }
        ordinary = metrics.get("ordinary-append-mixed", {}).get("latency", {})
        replay = metrics.get("keyed-append-replay", {}).get("latency", {})
        safe_run["ordinaryP99Us"] = ordinary.get("p99Us")
        safe_run["ordinaryP95Us"] = ordinary.get("p95Us")
        safe_run["ordinaryMaxUs"] = ordinary.get("maxUs")
        safe_run["ordinarySamples"] = ordinary.get("samples")
        safe_run["replayP95Us"] = replay.get("p95Us")
        safe_runs.append(safe_run)

    gate = _object(report.get("gate"), "gate", errors)
    outcome = gate.get("outcome")
    if outcome not in {"pass", "fail", "not-applicable", "not-measured"}:
        errors.append("gate.outcome: unknown outcome")
    elif outcome != "not-applicable":
        errors.append("gate.outcome: APFS is report-only, expected not-applicable")
    if gate.get("filesystem") != "apfs":
        errors.append("gate.filesystem: expected apfs")
    if gate.get("durabilityMeasured") is not True:
        errors.append("gate.durabilityMeasured: expected true")
    if gate.get("runs") != expected_runs:
        errors.append(f"gate.runs: expected {expected_runs}")
    budget = _number(gate.get("budgetP95Us"), "gate.budgetP95Us", errors)
    if budget is not None and budget != P95_BUDGET_US:
        errors.append("gate.budgetP95Us: unexpected budget")
    _string(gate.get("reason"), "gate.reason", errors)

    checks_raw = _array(gate.get("checks"), "gate.checks", errors)
    checks = {}
    for check_index, check_value in enumerate(checks_raw):
        check_where = f"gate.checks[{check_index}]"
        check = _object(check_value, check_where, errors)
        name = check.get("metric")
        if name not in GATE_METRICS:
            errors.append(f"{check_where}.metric: unexpected metric")
            continue
        if name in checks:
            errors.append(f"{check_where}.metric: duplicate metric")
            continue
        median_p95 = _number(
            check.get("medianP95Us"), f"{check_where}.medianP95Us", errors
        )
        values_raw = _array(check.get("runP95Us"), f"{check_where}.runP95Us", errors)
        values = []
        for value_index, value in enumerate(values_raw):
            number = _number(value, f"{check_where}.runP95Us[{value_index}]", errors)
            if number is not None:
                values.append(number)
        if len(values_raw) != expected_runs:
            errors.append(f"{check_where}.runP95Us: expected {expected_runs} values")
        passed = _boolean(check.get("passed"), f"{check_where}.passed", errors)
        if median_p95 is not None and len(values) == expected_runs:
            computed = median(values)
            if not math.isclose(median_p95, computed, rel_tol=0.0, abs_tol=1e-9):
                errors.append(f"{check_where}.medianP95Us: does not match run values")
            if passed is not None and passed != (computed < P95_BUDGET_US):
                errors.append(f"{check_where}.passed: inconsistent with median")
            for index, value in enumerate(values):
                if index >= len(safe_runs):
                    break
                run_value = (
                    safe_runs[index]
                    .get("metrics", {})
                    .get(name, {})
                    .get("latency", {})
                    .get("p95Us")
                )
                if run_value is not None and not math.isclose(
                    value, run_value, rel_tol=0.0, abs_tol=1e-9
                ):
                    errors.append(f"{check_where}.runP95Us[{index}]: mismatch")
        checks[name] = {
            "medianP95Us": median_p95,
            "runP95Us": values,
            "passed": passed,
        }
    for name in GATE_METRICS:
        if name not in checks:
            errors.append(f"gate.checks: missing {name}")

    if errors:
        raise Failure(errors[:50])
    return {
        "schemaVersion": SCHEMA_VERSION,
        "generatedAtEpochMs": generated,
        "profile": PROFILE_NAME,
        "system": {
            "os": "macos",
            "architecture": architecture,
            "logicalCpus": logical_cpus,
            "releaseBuild": True,
        },
        "runCount": len(runs_raw),
        "runs": safe_runs,
        "gate": {
            "outcome": outcome,
            "filesystem": "apfs",
            "durabilityMeasured": True,
            "runs": expected_runs,
            "budgetP95Us": P95_BUDGET_US,
            "checks": checks,
        },
    }


def validate_provenance(provenance, args):
    errors = []
    if not isinstance(provenance, dict):
        raise Failure("provenance: expected an object")
    if provenance.get("schemaVersion") != SCHEMA_VERSION:
        errors.append("provenance: unsupported schemaVersion")
    candidate = _object(provenance.get("candidate"), "provenance.candidate", errors)
    if candidate.get("sha") != args.candidate_sha:
        errors.append("provenance: candidate SHA does not match the dispatch input")
    if candidate.get("head") != args.candidate_sha:
        errors.append("provenance: candidate checkout HEAD mismatch")
    if candidate.get("repository") != args.repository:
        errors.append("provenance: candidate repository mismatch")
    workflow = _object(provenance.get("workflow"), "provenance.workflow", errors)
    if workflow.get("sha") != args.workflow_sha:
        errors.append("provenance: workflow SHA mismatch")
    if workflow.get("repository") != args.repository:
        errors.append("provenance: workflow repository mismatch")
    if str(workflow.get("runId")) != str(args.run_id):
        errors.append("provenance: workflow run id mismatch")
    if str(workflow.get("runAttempt")) != str(args.run_attempt):
        errors.append("provenance: workflow run attempt mismatch")
    controller = _object(provenance.get("controller"), "provenance.controller", errors)
    if controller.get("head") != args.workflow_sha:
        errors.append("provenance: controller checkout mismatch")
    data_dir = _string(provenance.get("dataDir"), "provenance.dataDir", errors)
    if errors:
        raise Failure(errors)
    return {
        "candidateSha": args.candidate_sha,
        "workflowSha": args.workflow_sha,
        "workflowRef": safe_text(workflow.get("ref")),
        "runId": safe_text(workflow.get("runId"), 32),
        "runAttempt": safe_text(workflow.get("runAttempt"), 16),
        "dataDir": safe_text(data_dir),
        "createdAtEpochMs": provenance.get("createdAtEpochMs")
        if is_int(provenance.get("createdAtEpochMs"))
        else None,
    }


def validate_filesystem_evidence(evidence, label, require_fresh, expected_data_dir=None):
    errors = []
    if not isinstance(evidence, dict):
        raise Failure(f"{label}: expected an object")
    if evidence.get("verified") is not True:
        errors.append(f"{label}: filesystem verification did not succeed")
    if expected_data_dir is not None and evidence.get("dataDir") != expected_data_dir:
        errors.append(f"{label}: data directory does not match provenance")
    if evidence.get("apfs") is not True:
        errors.append(f"{label}: filesystem is not APFS")
    if require_fresh and evidence.get("fresh") is not True:
        errors.append(f"{label}: data directory was not fresh")
    device = evidence.get("device")
    if not isinstance(device, str) or not device.startswith("/dev/"):
        errors.append(f"{label}: invalid device")
        device = None
    mount = evidence.get("diskutilMountPoint")
    if not isinstance(mount, str) or not mount:
        errors.append(f"{label}: missing mount point")
        mount = None
    personality = evidence.get("filesystemPersonality")
    filesystem_type = evidence.get("filesystemType")
    apfs = (isinstance(personality, str) and personality.strip().upper() == "APFS") or (
        isinstance(filesystem_type, str) and filesystem_type.strip().lower() == "apfs"
    )
    if not apfs:
        errors.append(f"{label}: diskutil did not report APFS")
    if errors:
        raise Failure(errors)
    return {
        "device": safe_text(device, 80),
        "mountPoint": safe_text(mount, 160),
        "personality": safe_text(personality, 80),
        "filesystemType": safe_text(filesystem_type, 80),
        "volumeName": safe_text(evidence.get("volumeName"), 80),
        "dfMountPoint": safe_text(evidence.get("dfMountPoint"), 160),
        "fresh": evidence.get("fresh") is True,
    }


def validate_command_evidence(command_evidence, data_dir, label):
    errors = []
    if not isinstance(command_evidence, dict):
        raise Failure(f"{label}: expected an object")
    if command_evidence.get("dataDir") != data_dir:
        errors.append(f"{label}: data directory mismatch")
    build = _array(command_evidence.get("build"), f"{label}.build", errors)
    bench = _array(command_evidence.get("benchmark"), f"{label}.benchmark", errors)
    if build:
        for item in build:
            if not isinstance(item, str):
                errors.append(f"{label}.build: non-string argument")
                break
        for flag in ("build", "--locked", "--release"):
            if flag not in build:
                errors.append(f"{label}.build: missing {flag}")
    if bench:
        for item in bench:
            if not isinstance(item, str):
                errors.append(f"{label}.benchmark: non-string argument")
                break
        required = [
            "run",
            "--locked",
            "--release",
            "-p",
            "kindling-bench",
            "--profile",
            PROFILE_NAME,
            "--only-group",
            KEYED_GROUP,
            "--runs",
            str(EXPECTED_RUNS),
            "--data-dir",
            "--pretty",
        ]
        for flag in required:
            if flag not in bench:
                errors.append(f"{label}.benchmark: missing {flag}")
        if "--data-dir" in bench:
            position = bench.index("--data-dir")
            if position + 1 >= len(bench) or bench[position + 1] != data_dir:
                errors.append(f"{label}.benchmark: wrong data directory")
    if errors:
        raise Failure(errors)
    return {
        "build": [safe_text(item, 200) for item in build if isinstance(item, str)],
        "benchmark": [safe_text(item, 200) for item in bench if isinstance(item, str)],
    }


def format_us(value):
    return f"{value:.3f}"


def render_summary(status, errors, provenance, validated=None, build_exit=None, benchmark_exit=None):
    lines = [
        "## APFS benchmark report",
        "",
        "**Report-only on APFS; not power-loss proof.** GitHub-hosted macOS "
        "results are ephemeral VM observations, not an APFS numeric gate. The "
        "ext4 1 ms p95 budget is not an APFS threshold.",
        "",
        f"- Candidate SHA: `{provenance['candidateSha']}`",
        f"- Workflow SHA: `{provenance['workflowSha']}`",
        f"- Status: **{status}**"
        + (
            " (candidate-asserted, internally consistent; not independent proof of execution)"
            if status == "valid"
            else ""
        ),
    ]
    if build_exit is not None:
        lines.append(f"- Candidate build exit: `{build_exit}`")
    if benchmark_exit is not None:
        lines.append(f"- Candidate benchmark exit: `{benchmark_exit}`")
    lines.append(
        "- Raw build/benchmark artifacts are untrusted evidence; this summary "
        "uses fixed labels, validated SHAs and validated numbers only."
    )
    if errors:
        lines += ["", "### Why the report is invalid", ""]
        for error in errors[:30]:
            lines.append(f"- {error}")
        lines.append("")
        return "\n".join(lines)
    if validated:
        lines += [
            "",
            "| Run | ordinary p99 (us) | ordinary p95 (us) | ordinary max (us) | ordinary samples | replay p95 (us) |",
            "| ---: | ---: | ---: | ---: | ---: | ---: |",
        ]
        for run in validated["runs"]:
            lines.append(
                "| {index} | {p99} | {p95} | {max_us} | {samples} | {replay} |".format(
                    index=run["index"],
                    p99=format_us(run["ordinaryP99Us"]),
                    p95=format_us(run["ordinaryP95Us"]),
                    max_us=format_us(run["ordinaryMaxUs"]),
                    samples=run["ordinarySamples"],
                    replay=format_us(run["replayP95Us"]),
                )
            )
        lines += [
            "",
            "Durability fields in every run: filesystem `apfs`, synchronous "
            f"`{SYNCHRONOUS}`, fullfsync `true`, checkpointFullfsync `true`, "
            "durabilityMeasured `true`. Gate outcome: `not-applicable`. "
            "All five runs are reported; no favourable-run selection.",
            "",
            "macOS caveat: `F_FULLFSYNC`/APFS flush behavior and the hosted "
            "runner's virtualized storage are not a power-loss test. A crash "
            "or power-loss durability claim needs separate physical-media "
            "evidence.",
            "",
        ]
    return "\n".join(lines)


def render_markdown(status, errors, provenance, filesystem, toolchain, host, command, validated, build_exit, benchmark_exit):
    provenance = {
        "candidateSha": safe_text(provenance.get("candidateSha"), 40),
        "workflowSha": safe_text(provenance.get("workflowSha"), 40),
        "workflowRef": safe_text(provenance.get("workflowRef")),
        "runId": safe_text(provenance.get("runId"), 32),
        "runAttempt": safe_text(provenance.get("runAttempt"), 16),
        "dataDir": safe_text(provenance.get("dataDir")),
    }
    filesystem = {
        key: safe_text(value, 160) if isinstance(value, str) else value
        for key, value in filesystem.items()
    }
    toolchain = {
        key: safe_text(value, 160) if isinstance(value, str) else value
        for key, value in toolchain.items()
    }
    host = {
        key: safe_text(value, 160) if isinstance(value, str) else value
        for key, value in host.items()
    }
    command = {
        "build": [safe_text(item, 200) for item in command.get("build", [])],
        "benchmark": [safe_text(item, 200) for item in command.get("benchmark", [])],
    }
    lines = [
        "# APFS benchmark report",
        "",
        f"Status: **{status}**"
        + (
            " (candidate-asserted, internally consistent; not independent proof of execution)"
            if status == "valid"
            else ""
        )
        + ". APFS is report-only; no APFS numeric gate is applied.",
        "",
        "## Provenance",
        "",
        f"- Candidate: `{provenance['candidateSha']}` (exact immutable checkout)",
        f"- Workflow revision: `{provenance['workflowSha']}`",
        f"- Workflow ref: {provenance['workflowRef']}",
        f"- Run: {provenance['runId']} attempt {provenance['runAttempt']}",
        f"- Data directory: {provenance['dataDir']}",
        "- Candidate fetch: unauthenticated HTTPS, exact 40-hex SHA, clean detached checkout.",
        "- Controller: fresh checkout of the workflow revision; candidate helpers are never used.",
        "",
        "## Host and toolchain",
        "",
        f"- macOS: {host.get('macosProductVersion', '')} ({host.get('macosBuildVersion', '')})",
        f"- Kernel: {host.get('kernel', '')}",
        f"- Architecture: {host.get('architecture', '')}",
        f"- CPU: {host.get('cpuModel', '')}",
        f"- Logical CPUs: {host.get('logicalCpus', '')}",
        f"- cargo: {toolchain.get('cargoVersion', '')}",
        f"- rustc: {toolchain.get('rustcVersion', '')}",
        "",
        "## Filesystem verification (df + diskutil)",
        "",
        f"- Device: {filesystem.get('device', '')}",
        f"- Mount point: {filesystem.get('mountPoint', '')}",
        f"- Personality: {filesystem.get('personality', '')} ({filesystem.get('filesystemType', '')})",
        f"- Volume: {filesystem.get('volumeName', '')}",
        f"- Fresh empty data directory: {filesystem.get('fresh', False)}",
        "",
        "## Command",
        "",
        "```sh",
        " ".join(command.get("benchmark", [])),
        "```",
        "",
        f"Candidate build exit: `{build_exit}`; candidate benchmark exit: `{benchmark_exit}`.",
        "",
    ]
    if validated:
        lines += [
            "## All runs",
            "",
            "| Run | ordinary p99 (us) | ordinary p95 (us) | ordinary max (us) | ordinary samples | replay p95 (us) |",
            "| ---: | ---: | ---: | ---: | ---: | ---: |",
        ]
        for run in validated["runs"]:
            lines.append(
                "| {index} | {p99} | {p95} | {max_us} | {samples} | {replay} |".format(
                    index=run["index"],
                    p99=format_us(run["ordinaryP99Us"]),
                    p95=format_us(run["ordinaryP95Us"]),
                    max_us=format_us(run["ordinaryMaxUs"]),
                    samples=run["ordinarySamples"],
                    replay=format_us(run["replayP95Us"]),
                )
            )
        lines += [
            "",
            "## Durability fields (every run)",
            "",
            "| Run | filesystem | synchronous | fullfsync | checkpointFullfsync | durabilityMeasured |",
            "| ---: | --- | --- | --- | --- | --- |",
        ]
        for run in validated["runs"]:
            durability = run["durability"]
            lines.append(
                f"| {run['index']} | {durability['filesystem']} | "
                f"{durability['synchronous']} | {str(durability['fullfsync']).lower()} | "
                f"{str(durability['checkpointFullfsync']).lower()} | "
                f"{str(durability['durabilityMeasured']).lower()} |"
            )
        lines += [
            "",
            "## Gate object (reported, not an APFS gate)",
            "",
            "The candidate's gate outcome is `not-applicable` on APFS. The "
            "1 ms p95 budget is an ext4 release gate only. Its presence in the "
            "JSON is not an APFS pass/fail threshold.",
            "",
        ]
    if errors:
        lines += ["## Validation failures", ""]
        for error in errors:
            lines.append(f"- {error}")
        lines.append("")
    lines += [
        "## Interpretation and caveats",
        "",
        "- These are reports from an ephemeral GitHub-hosted macOS VM on "
        "shared/virtualized storage. They are not bare-metal APFS numbers and "
        "must not be turned into an APFS numeric release gate.",
        "- The benchmark process is candidate-controlled. Schema and provenance "
        "checks cannot prove that the exact code ran or that the numbers were "
        "measured honestly; a malicious candidate can replay or fabricate JSON. "
        "Treat a valid report as candidate-asserted, internally consistent "
        "evidence, not independent measurement.",
        "- `F_FULLFSYNC`/APFS flush semantics do not prove power-loss "
        "durability. Power-loss evidence needs separate physical-media "
        "testing; process-crash tests are not power-loss tests either.",
        "- Ordinary p99 is reported for every run because "
        "`checkpoint_fullfsync` cost can dominate even when a median looks "
        "healthy. All five runs are retained, including unfavourable runs.",
        "- Raw build/benchmark artifacts are untrusted candidate output. "
        "Validate the schema and provenance before citing them; never execute "
        "them or paste them into an Actions command file.",
        "",
    ]
    return "\n".join(lines)


def command_report(args):
    errors = []
    candidate_sha = args.candidate_sha
    workflow_sha = args.workflow_sha
    if not SHA_RE.fullmatch(candidate_sha):
        candidate_sha = "invalid"
        errors.append("dispatch candidate SHA is invalid")
    if not SHA_RE.fullmatch(workflow_sha):
        workflow_sha = "invalid"
        errors.append("workflow SHA is invalid")
    provenance = {
        "candidateSha": candidate_sha,
        "workflowSha": workflow_sha,
        "workflowRef": "",
        "runId": safe_text(args.run_id, 32),
        "runAttempt": safe_text(args.run_attempt, 16),
        "dataDir": "",
        "createdAtEpochMs": None,
    }
    try:
        raw_provenance = read_json(
            pathlib.Path(args.pre_dir) / "provenance.json", "pre provenance"
        )
        provenance = validate_provenance(raw_provenance, args)
    except Failure as error:
        errors.extend(error.errors)
    try:
        pre_head = read_small_text(
            pathlib.Path(args.pre_dir) / "candidate-head.txt", "pre candidate head"
        ).strip()
        pre_status = read_small_text(
            pathlib.Path(args.pre_dir) / "candidate-status.txt",
            "pre candidate status",
        )
        if pre_head != candidate_sha:
            errors.append("pre candidate head does not match the dispatch SHA")
        if pre_status.strip():
            errors.append("candidate checkout was not clean after fetch")
    except Failure as error:
        errors.extend(error.errors)

    filesystem = {}
    try:
        raw_filesystem = read_json(
            pathlib.Path(args.pre_dir) / "filesystem.json", "pre filesystem"
        )
        filesystem = validate_filesystem_evidence(
            raw_filesystem,
            "pre filesystem",
            require_fresh=True,
            expected_data_dir=provenance.get("dataDir") or None,
        )
    except Failure as error:
        errors.extend(error.errors)

    host = {}
    toolchain = {}
    if provenance.get("dataDir"):
        try:
            raw_host = read_json(pathlib.Path(args.pre_dir) / "host.json", "host")
            if isinstance(raw_host, dict):
                host = {
                    "macosProductVersion": safe_text(raw_host.get("macosProductVersion"), 40),
                    "macosBuildVersion": safe_text(raw_host.get("macosBuildVersion"), 40),
                    "kernel": safe_text(raw_host.get("kernel"), 80),
                    "architecture": safe_text(raw_host.get("architecture"), 20),
                    "cpuModel": safe_text(raw_host.get("cpuModel"), 120),
                    "logicalCpus": raw_host.get("logicalCpus")
                    if is_int(raw_host.get("logicalCpus"))
                    else "",
                }
            else:
                errors.append("host evidence is not an object")
            raw_toolchain = read_json(
                pathlib.Path(args.pre_dir) / "toolchain.json", "toolchain"
            )
            if isinstance(raw_toolchain, dict):
                toolchain = {
                    "cargoVersion": safe_text(raw_toolchain.get("cargoVersion"), 120),
                    "rustcVersion": safe_text(raw_toolchain.get("rustcVersion"), 120),
                }
            else:
                errors.append("toolchain evidence is not an object")
        except Failure as error:
            errors.extend(error.errors)

    command = {"build": [], "benchmark": []}
    try:
        raw_command = read_json(
            pathlib.Path(args.pre_dir) / "command.json", "command evidence"
        )
        command = validate_command_evidence(
            raw_command, provenance.get("dataDir", ""), "command evidence"
        )
    except Failure as error:
        errors.extend(error.errors)

    build_exit = None
    try:
        build_exit = parse_exit(pathlib.Path(args.build_dir) / "build.exit", "build exit")
        if build_exit != 0:
            errors.append("candidate build did not succeed")
        for name in ("build.stdout.log", "build.stderr.log"):
            read_bytes(pathlib.Path(args.build_dir) / name, f"build {name}")
        build_head = read_small_text(
            pathlib.Path(args.build_dir) / "candidate-head.txt",
            "build candidate head",
        ).strip()
        build_status = read_small_text(
            pathlib.Path(args.build_dir) / "candidate-status.txt",
            "build candidate status",
        )
        if build_head != candidate_sha:
            errors.append("build candidate head does not match the dispatch SHA")
        if build_status.strip():
            errors.append("candidate checkout was not clean before the build")
    except Failure as error:
        errors.extend(error.errors)

    benchmark_exit = None
    validated = None
    try:
        benchmark_exit = parse_exit(
            pathlib.Path(args.raw_dir) / "benchmark.exit", "benchmark exit"
        )
    except Failure as error:
        errors.extend(error.errors)
    if benchmark_exit is not None and benchmark_exit != 0:
        errors.append("candidate benchmark did not succeed")
    if build_exit == 0 and benchmark_exit == 0:
        try:
            report = read_json(
                pathlib.Path(args.raw_dir) / "benchmark.stdout.json",
                "benchmark stdout",
            )
            validated = validate_benchmark_report(report)
        except Failure as error:
            errors.extend(error.errors)
        try:
            read_bytes(
                pathlib.Path(args.raw_dir) / "benchmark.stderr.log",
                "benchmark stderr",
            )
        except Failure as error:
            errors.extend(error.errors)
        try:
            post_filesystem = read_json(
                pathlib.Path(args.raw_dir) / "benchmark.filesystem.json",
                "benchmark filesystem",
            )
            post = validate_filesystem_evidence(
                post_filesystem,
                "benchmark filesystem",
                require_fresh=True,
                expected_data_dir=provenance.get("dataDir") or None,
            )
            if filesystem and post["device"] != filesystem["device"]:
                errors.append("benchmark filesystem: device differs from preparation")
        except Failure as error:
            errors.extend(error.errors)
        try:
            raw_post_command = read_json(
                pathlib.Path(args.raw_dir) / "benchmark.command.json",
                "benchmark command evidence",
            )
            if isinstance(raw_post_command, dict):
                post_command = validate_command_evidence(
                    {
                        "build": command.get("build", []),
                        "benchmark": raw_post_command.get("benchmark"),
                        "dataDir": raw_post_command.get("dataDir"),
                    },
                    provenance.get("dataDir", ""),
                    "benchmark command evidence",
                )
                if post_command["benchmark"] != command.get("benchmark"):
                    errors.append("benchmark command evidence: command changed")
            else:
                errors.append("benchmark command evidence: expected an object")
        except Failure as error:
            errors.extend(error.errors)
    elif build_exit == 0 and benchmark_exit == 0 and validated is None:
        errors.append("benchmark report was not validated")

    unique_errors = list(dict.fromkeys(errors))
    status = "valid" if not unique_errors else "invalid"
    summary = render_summary(
        status,
        unique_errors,
        provenance,
        validated=validated,
        build_exit=build_exit,
        benchmark_exit=benchmark_exit,
    )
    report_json = {
        "schemaVersion": SCHEMA_VERSION,
        "status": status,
        "candidateSha": provenance["candidateSha"],
        "workflowSha": provenance["workflowSha"],
        "buildExit": build_exit,
        "benchmarkExit": benchmark_exit,
        "filesystem": filesystem,
        "host": host,
        "toolchain": toolchain,
        "command": command,
        "errors": unique_errors,
        "validated": validated,
        "interpretation": {
            "apfsGate": "not-applicable",
            "powerLossProof": False,
            "rawArtifactsTrusted": False,
            "candidateAsserted": True,
            "independentlyMeasured": False,
            "allRunsReported": validated is not None,
        },
    }
    out_dir = pathlib.Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    write_json(out_dir / "report.json", report_json)
    write_text(
        out_dir / "report.md",
        render_markdown(
            status,
            unique_errors,
            provenance,
            filesystem,
            toolchain,
            host,
            command,
            validated,
            build_exit,
            benchmark_exit,
        ),
    )
    write_text(out_dir / "summary.md", summary)
    print(f"APFS benchmark report: {status}")
    return 0 if status == "valid" else 1


def build_parser():
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="subcommand", required=True)

    prepare = subparsers.add_parser("prepare", help="verify APFS and fetch the candidate")
    prepare.add_argument("--candidate-sha", required=True)
    prepare.add_argument("--workflow-sha", required=True)
    prepare.add_argument("--workflow-ref", default="")
    prepare.add_argument("--repository", required=True)
    prepare.add_argument("--run-id", required=True)
    prepare.add_argument("--run-attempt", required=True)
    prepare.add_argument("--controller-dir", required=True)
    prepare.add_argument("--work-dir", required=True)
    prepare.add_argument("--pre-dir", required=True)
    prepare.set_defaults(function=command_prepare)

    build = subparsers.add_parser("execute-build", help="build the untrusted candidate")
    build.add_argument("--candidate-sha", required=True)
    build.add_argument("--work-dir", required=True)
    build.add_argument("--capture-dir", required=True)
    build.add_argument("--out-dir", required=True)
    build.set_defaults(function=command_execute_build)

    bench = subparsers.add_parser(
        "execute-benchmark", help="run the untrusted candidate benchmark"
    )
    bench.add_argument("--candidate-sha", required=True)
    bench.add_argument("--work-dir", required=True)
    bench.add_argument("--build-dir", required=True)
    bench.add_argument("--capture-dir", required=True)
    bench.add_argument("--out-dir", required=True)
    bench.add_argument("--data-dir", required=True)
    bench.set_defaults(function=command_execute_benchmark)

    report = subparsers.add_parser("report", help="validate evidence and render the report")
    report.add_argument("--candidate-sha", required=True)
    report.add_argument("--workflow-sha", required=True)
    report.add_argument("--repository", required=True)
    report.add_argument("--run-id", required=True)
    report.add_argument("--run-attempt", required=True)
    report.add_argument("--pre-dir", required=True)
    report.add_argument("--build-dir", required=True)
    report.add_argument("--raw-dir", required=True)
    report.add_argument("--out-dir", required=True)
    report.set_defaults(function=command_report)
    return parser


def main(argv=None):
    args = build_parser().parse_args(argv)
    try:
        return args.function(args)
    except Failure as error:
        for message in error.errors:
            print(f"ERROR: {message}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())