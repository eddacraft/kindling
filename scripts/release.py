#!/usr/bin/env python3
"""Read-only Kindling release evidence preflight.

This is the only implemented release stage. It checks a local candidate
description and a local evidence manifest; it never builds, installs, fetches,
publishes, cleans up, or executes a command found in evidence. Publication and
post-publish verification remain explicit manual, unimplemented stages.

See docs/guides/release-runbook.md for the evidence contract.
"""

import argparse
import datetime as datetime_module
import json
import math
import os
import pathlib
import re
import subprocess
import sys

SCHEMA_VERSION = 1
REPOSITORY = "eddacraft/kindling"
SHA_PATTERN = re.compile(r"^[0-9a-f]{40}$")
VERSION_PATTERN = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.]+)?$")
# Proposed configurable default for this process hardening, not a previously
# ratified freshness policy. The owner must accept it before adoption.
DEFAULT_MAX_OBSERVATION_AGE_DAYS = 7
MAX_FUTURE_SKEW = datetime_module.timedelta(minutes=5)

BUILD_TARGETS = (
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-gnu",
)
PUBLISHED_CRATES = (
    "kindling-types",
    "kindling-store",
    "kindling-provider",
    "kindling-service",
    "kindling-server",
    "kindling-client",
    "kindling-runtime",
    "eddacraft-kindling",
)
FAILPOINT_JOB_ALIASES = {
    "ubuntu": ("ubuntu", "ubuntu-latest", "failpoints (ubuntu-latest)"),
    "macos": ("macos", "macos-latest", "failpoints (macos-latest)"),
    "windows-tcp": (
        "windows-tcp", "windows-latest", "failpoints (windows tcp)",
    ),
}
DOC_CHECKS = (
    "release_docs",
    "upgrade_notes",
    "daemon_restart",
    "bundle_compatibility",
    "macos_durability_caveat",
    "hosted_cli_reference",
    "hosted_install_guide",
    "readme_install",
)
# The four advisory identifiers are data-only review-scope keys. The evidence
# file must never contain advisory details, conclusions or exploit material.
SECURITY_ADVISORIES = (
    "GHSA-jx2j-p2x6-3fwr",
    "GHSA-r2h2-m43q-j62x",
    "GHSA-cm97-gg6r-7v24",
    "GHSA-5qfw-p5w5-5j9c",
)
SECURITY_REVIEW_TOPICS = {
    "url_redaction": "URL redaction",
    "shell_assignment_redaction": "shell-assignment redaction",
    "capture_truncation": "capture truncation",
    "windows_path_acl": "Windows path/ACL handling",
    "credential_cleanup_ownership": "credential cleanup ownership",
    "default_backlog_upgrade_transitions": (
        "default-backlog upgrade transitions"
    ),
}
QUALIFYING_DISPOSITIONS = ("accepted", "remediated", "not-applicable")
BLOCKING_DISPOSITIONS = ("hold", "reject", "rejected")
PLACEHOLDERS = frozenset(
    {
        "none", "n/a", "na", "tbd", "todo", "unknown", "ci", "automation",
        "bot",
    }
)
LOCAL_CHECK_COMMANDS = {
    "cargo_fmt": "cargo fmt --all -- --check",
    "cargo_clippy": "cargo clippy --all-targets --all-features -- -D warnings",
    "cargo_build": "cargo build --release",
    "cargo_test": "cargo test",
    "schema_sync": "scripts/sync-vendored-schema.sh",
    "pnpm_build": "pnpm run build",
    "pnpm_type_check": "pnpm run type-check",
    "pnpm_lint": "pnpm run lint",
    "pnpm_test": "pnpm run test",
    "vsix_package": (
        "pnpm --filter @eddacraft/kindling-adapter-vscode run package "
        "-- --out /tmp/kindling-vsix"
    ),
    "release_docs": (
        "python3 scripts/check-release-docs.py --release-version <version>"
    ),
}
PUBLISH_PREFLIGHT_COMMAND = "DRY_RUN=1 scripts/publish.sh"
APFS_CONTROLLER_REF = "refs/heads/main"
APFS_WORKFLOW_REF_PREFIX = (
    f"{REPOSITORY}/.github/workflows/apfs-benchmark.yml@"
)


def workflow_ref_name(value):
    """Return the ref component of GitHub's full workflow_ref string."""
    if value.startswith(APFS_WORKFLOW_REF_PREFIX):
        return value[len(APFS_WORKFLOW_REF_PREFIX):]
    return value

# external: time-varying observation, refreshed within the freshness window.
# immutable: test evidence bound to the exact candidate SHA and version.
REQUIRED_RECORDS = {
    "ext4_gate": "immutable",
    "local_checks": "immutable",
    "apfs_report": "external",
    "packaged_crates_roundtrip": "immutable",
    "publish_preflight": "immutable",
    "failpoint_matrix": "external",
    "plugin_upgrade": "immutable",
    "docs_qualification": "external",
    "security_acceptance": "external",
    "josh_authorization": "external",
}
# Optional: records the manual release.yml rehearsal build when it was used.
OPTIONAL_RECORDS = {
    "candidate_build": "external",
}


class EvidenceError(Exception):
    """An actionable input error; never a traceback for the operator."""


class DuplicateJSONKeyError(ValueError):
    """A JSON object repeated a key; ambiguous input is never accepted."""


def reject_duplicate_json_keys(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise DuplicateJSONKeyError(f"duplicate JSON key {key!r}")
        result[key] = value
    return result


def parse_json(text):
    return json.loads(text, object_pairs_hook=reject_duplicate_json_keys)


def has_exact_schema_version(data):
    # bool is an int subclass and 1.0 == 1, so equality alone would accept a
    # malformed schema version. The wire contract requires integer exactly 1.
    return type(data.get("schema_version")) is int and (
        data.get("schema_version") == SCHEMA_VERSION
    )


def parse_timestamp(value):
    if not isinstance(value, str) or not value.strip():
        raise ValueError("must be an RFC3339 timestamp string")
    text = value.strip()
    if text.endswith("Z"):
        text = text[:-1] + "+00:00"
    try:
        parsed = datetime_module.datetime.fromisoformat(text)
    except ValueError:
        raise ValueError(f"invalid RFC3339 timestamp {value!r}") from None
    if parsed.tzinfo is None:
        raise ValueError(f"timestamp {value!r} must include a timezone")
    return parsed.astimezone(datetime_module.timezone.utc)


def is_number(value):
    return (
        isinstance(value, (int, float))
        and not isinstance(value, bool)
        and math.isfinite(value)
    )


def load_json_object(path, label):
    if not path.is_file():
        raise EvidenceError(f"{label} file not found: {path}")
    try:
        data = parse_json(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError, DuplicateJSONKeyError) as exc:
        raise EvidenceError(f"{label} file {path} is not readable JSON: {exc}") from None
    if not isinstance(data, dict):
        raise EvidenceError(f"{label} file {path} must contain a JSON object")
    return data


def resolve_path(root, value):
    path = pathlib.Path(value)
    return path if path.is_absolute() else root / path


def git_environment():
    env = dict(os.environ)
    env.pop("GIT_DIR", None)
    env.pop("GIT_WORK_TREE", None)
    # Read-only metadata checks must never take optional index locks or race a
    # concurrent writer in the candidate checkout.
    env["GIT_OPTIONAL_LOCKS"] = "0"
    return env


def run_git(root, *args):
    # Fixed git metadata reads only. No command from candidate/evidence data is
    # ever executed, and no shell is involved.
    env = git_environment()
    try:
        return subprocess.run(
            ["git", "-C", str(root), *args],
            capture_output=True,
            text=True,
            check=False,
            env=env,
        )
    except OSError as exc:
        raise EvidenceError(f"cannot run read-only git metadata check: {exc}") from None


def check_checkout(root, candidate_sha):
    errors = []
    head = run_git(root, "rev-parse", "HEAD")
    if head.returncode != 0:
        errors.append(
            "candidate checkout: cannot read HEAD; run preflight from a git "
            f"worktree at the candidate commit ({head.stderr.strip()})"
        )
        return errors
    actual_head = head.stdout.strip()
    if actual_head != candidate_sha:
        errors.append(
            f"candidate checkout: HEAD is {actual_head}, expected the full "
            f"candidate SHA {candidate_sha}"
        )
    status = run_git(root, "status", "--porcelain", "--untracked-files=no")
    if status.returncode != 0:
        errors.append(
            "candidate checkout: cannot read tracked working-tree status "
            f"({status.stderr.strip()})"
        )
    elif status.stdout.strip():
        errors.append(
            "candidate checkout: tracked working tree is dirty; check out the "
            "exact candidate commit with no tracked modifications"
        )
    return errors


def read_version_file(path, label, errors):
    try:
        data = parse_json(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError, DuplicateJSONKeyError) as exc:
        errors.append(f"version: cannot read {label}: {exc}")
        return None
    version = data.get("version") if isinstance(data, dict) else None
    if not isinstance(version, str) or not version:
        errors.append(f"version: {label} has no non-empty version")
        return None
    return version


def check_versions(root, version):
    errors = []
    cargo = root / "Cargo.toml"
    try:
        text = cargo.read_text(encoding="utf-8")
    except OSError as exc:
        errors.append(f"version: cannot read Cargo.toml: {exc}")
        text = ""
    match = re.search(
        r"^\[workspace\.package\][^\[]*?^version\s*=\s*\"([^\"]+)\"",
        text,
        re.MULTILINE | re.DOTALL,
    )
    if not match:
        errors.append("version: Cargo.toml has no [workspace.package] version")
    elif match.group(1) != version:
        errors.append(
            f"version: Cargo.toml workspace version {match.group(1)!r} does not "
            f"match candidate version {version!r}"
        )

    manifests = [("package.json", root / "package.json")]
    package_manifests = sorted(root.glob("packages/*/package.json"))
    if not package_manifests:
        errors.append("version: no packages/*/package.json manifests found")
    manifests.extend((str(path.relative_to(root)), path) for path in package_manifests)
    if not (root / "packages/kindling-adapter-vscode/package.json").is_file():
        errors.append("version: packages/kindling-adapter-vscode/package.json is missing")

    for label, path in manifests:
        found = read_version_file(path, label, errors)
        if found is not None and found != version:
            errors.append(
                f"version: {label} version {found!r} does not match candidate "
                f"version {version!r}"
            )
    return errors


class RecordCheck:
    def __init__(self, candidate_sha, version, now, max_observation_age):
        self.candidate_sha = candidate_sha
        self.version = version
        self.now = now
        self.max_observation_age = max_observation_age
        self.errors = []

    def require(self, condition, message):
        if not condition:
            self.errors.append(message)

    def binding(self, record, name):
        if record.get("candidate_sha") != self.candidate_sha:
            self.errors.append(
                f"{name}: candidate_sha must be the full candidate "
                f"{self.candidate_sha}"
            )
        if record.get("version") != self.version:
            self.errors.append(
                f"{name}: version must be {self.version!r} for this candidate"
            )

    def string(self, record, key, name):
        value = record.get(key)
        if not isinstance(value, str) or not value.strip():
            self.errors.append(f"{name}: {key} must be a non-empty string")
            return None
        return value.strip()

    def non_placeholder_string(self, record, key, name, expectation):
        value = self.string(record, key, name)
        if value is not None and value.strip().lower() in PLACEHOLDERS:
            self.errors.append(
                f"{name}: {key} must be {expectation}, not a placeholder"
            )
        return value

    def timestamp(self, record, key, name, fresh):
        value = record.get(key)
        try:
            parsed = parse_timestamp(value)
        except ValueError as exc:
            self.errors.append(f"{name}: {key} {exc}")
            return
        if parsed > self.now + MAX_FUTURE_SKEW:
            self.errors.append(f"{name}: {key} is in the future ({value})")
        elif fresh and self.now - parsed > self.max_observation_age:
            days = self.max_observation_age.days
            self.errors.append(
                f"{name}: {key} is stale ({value}); external observations must "
                f"be re-observed within {days} days"
            )

    def workflow_run(self, record, name, workflow, candidate_head):
        self.require(
            record.get("repository") == REPOSITORY,
            f"{name}: repository must be {REPOSITORY!r}",
        )
        self.require(
            record.get("workflow") == workflow,
            f"{name}: workflow must be {workflow!r}",
        )
        self.require(
            record.get("event") == "workflow_dispatch",
            f"{name}: event must be 'workflow_dispatch' (manual dispatch, "
            "not a push or pull_request run)",
        )
        run_id = record.get("run_id")
        self.require(
            isinstance(run_id, int) and not isinstance(run_id, bool) and run_id > 0,
            f"{name}: run_id must be a positive integer",
        )
        run_url = self.string(record, "run_url", name)
        if run_url is not None:
            prefix = f"https://github.com/{REPOSITORY}/actions/runs/"
            self.require(
                run_url.startswith(prefix),
                f"{name}: run_url must be an {REPOSITORY} Actions run URL",
            )
            if isinstance(run_id, int) and not isinstance(run_id, bool):
                suffix = run_url[len(prefix):] if run_url.startswith(prefix) else ""
                self.require(
                    suffix == str(run_id) or suffix.startswith(f"{run_id}/"),
                    f"{name}: run_url must identify run_id {run_id}",
                )
        self.require(
            record.get("conclusion") == "success",
            f"{name}: conclusion must be 'success' (missing, pending, skipped "
            "or failed runs do not qualify)",
        )
        if candidate_head:
            head_sha = record.get("head_sha")
            if not isinstance(head_sha, str) or not SHA_PATTERN.fullmatch(head_sha):
                self.errors.append(f"{name}: head_sha must be a full 40-hex SHA")
            elif head_sha != self.candidate_sha:
                self.errors.append(
                    f"{name}: head_sha {head_sha} is not the candidate "
                    f"{self.candidate_sha}"
                )
        self.timestamp(record, "observed_at", name, fresh=True)


def check_candidate_build(record, check):
    name = "candidate_build"
    check.binding(record, name)
    check.workflow_run(record, name, ".github/workflows/release.yml", candidate_head=True)
    check.require(
        record.get("artifacts_only") is True,
        f"{name}: artifacts_only must be true; a rehearsal build is not a "
        "GitHub Release and must not upload release assets",
    )
    targets = record.get("targets")
    if not isinstance(targets, dict):
        check.errors.append(f"{name}: targets must be an object keyed by target triple")
    else:
        for target in BUILD_TARGETS:
            check.require(
                targets.get(target) == "success",
                f"{name}: target {target} must be 'success'",
            )


def check_ext4_gate(record, check):
    name = "ext4_gate"
    check.binding(record, name)
    check.timestamp(record, "recorded_at", name, fresh=False)
    check.string(record, "evidence_ref", name)
    # The command is retained for audit only. It is never executed.
    check.string(record, "command", name)
    check.require(
        record.get("filesystem") == "ext4",
        f"{name}: filesystem must be 'ext4'; APFS, tmpfs and other filesystems "
        "cannot satisfy the ext4 gate",
    )
    check.require(
        record.get("durability_measured") is True,
        f"{name}: durability_measured must be true",
    )
    check.require(
        record.get("outcome") == "pass",
        f"{name}: outcome must be 'pass'; a failed or unmeasured gate blocks "
        "the release and returns the decision to the maintainer",
    )
    runs = record.get("runs")
    check.require(
        isinstance(runs, int) and not isinstance(runs, bool) and runs == 5,
        f"{name}: runs must be 5 (the gate is the median of five runs)",
    )
    medians = record.get("median_p95_us")
    if not isinstance(medians, dict):
        check.errors.append(f"{name}: median_p95_us must be an object")
        return
    for workload in ("ordinary-append-mixed", "keyed-append-replay"):
        value = medians.get(workload)
        check.require(
            is_number(value) and 0 <= value < 1000,
            f"{name}: median_p95_us[{workload!r}] must be a number below "
            "1000 microseconds",
        )


def check_local_checks(record, check):
    name = "local_checks"
    check.binding(record, name)
    check.timestamp(record, "recorded_at", name, fresh=False)
    check.string(record, "evidence_ref", name)
    checks = record.get("checks")
    if not isinstance(checks, dict):
        check.errors.append(f"{name}: checks must be an object")
        return
    for step, command in LOCAL_CHECK_COMMANDS.items():
        check.require(
            checks.get(step) == "pass",
            f"{name}: checks.{step} must be 'pass' ({command})",
        )


def check_apfs_report(record, check):
    name = "apfs_report"
    check.binding(record, name)
    check.workflow_run(
        record, name, ".github/workflows/apfs-benchmark.yml", candidate_head=False
    )
    workflow_sha = record.get("workflow_sha")
    check.require(
        isinstance(workflow_sha, str) and bool(SHA_PATTERN.fullmatch(workflow_sha)),
        f"{name}: workflow_sha must be a full 40-hex SHA",
    )
    workflow_ref = check.non_placeholder_string(
        record, "workflow_ref", name, "the controller workflow ref"
    )
    controller_ref_short = (
        workflow_ref_name(workflow_ref) if workflow_ref is not None else None
    )
    if (
        controller_ref_short is not None
        and controller_ref_short != APFS_CONTROLLER_REF
    ):
        controller = record.get("controller_evidence")
        if not isinstance(controller, dict):
            check.errors.append(
                f"{name}: workflow_ref must be {APFS_CONTROLLER_REF!r}, or "
                "controller_evidence must record explicit human-approved "
                "immutable controller evidence"
            )
        else:
            controller_name = f"{name}: controller_evidence"
            controller_ref = check.non_placeholder_string(
                controller,
                "ref",
                controller_name,
                "an immutable controller ref or full commit SHA",
            )
            if controller_ref is not None:
                check.require(
                    controller_ref == workflow_ref,
                    f"{controller_name}.ref must equal workflow_ref",
                )
                controller_evidence_ref_short = workflow_ref_name(controller_ref)
                check.require(
                    SHA_PATTERN.fullmatch(controller_evidence_ref_short) is not None
                    or controller_evidence_ref_short.startswith("refs/tags/"),
                    f"{controller_name}.ref must be an immutable 40-hex "
                    "commit or refs/tags/... ref",
                )
            check.non_placeholder_string(
                controller,
                "approved_by",
                controller_name,
                "the human who approved the controller",
            )
            check.non_placeholder_string(
                controller,
                "reference",
                controller_name,
                "a protected human approval reference",
            )
    candidate_ref = record.get("candidate_ref")
    if candidate_ref is not None:
        candidate_ref = check.non_placeholder_string(
            record, "candidate_ref", name, "the distinct candidate ref"
        )
        if (
            candidate_ref is not None
            and controller_ref_short is not None
            and workflow_ref_name(candidate_ref) == controller_ref_short
        ):
            check.errors.append(
                f"{name}: candidate_ref must be distinct from the controller "
                "workflow_ref; candidate_sha remains the exact binding"
            )
    check.require(
        record.get("candidate_checkout_clean") is True,
        f"{name}: candidate_checkout_clean must be true",
    )
    check.require(
        record.get("report_valid") is True,
        f"{name}: report_valid must be true (the report job validated schema, "
        "provenance and filesystem evidence)",
    )
    check.require(
        record.get("filesystem") == "apfs",
        f"{name}: filesystem must be 'apfs'",
    )
    check.require(
        record.get("durability_measured") is True,
        f"{name}: durability_measured must be true",
    )
    run_count = record.get("run_count")
    check.require(
        isinstance(run_count, int)
        and not isinstance(run_count, bool)
        and run_count == 5,
        f"{name}: run_count must be 5",
    )
    check.require(
        record.get("outcome") == "not-applicable",
        f"{name}: outcome must be 'not-applicable'; APFS is report-only and "
        "must never be recorded as an APFS pass/fail gate or as ext4 evidence",
    )
    check.require(
        record.get("power_loss_proof") is False,
        f"{name}: power_loss_proof must be false; hosted APFS and failpoint "
        "results are not power-loss proof",
    )


def check_packaged_roundtrip(record, check):
    name = "packaged_crates_roundtrip"
    check.binding(record, name)
    check.timestamp(record, "recorded_at", name, fresh=False)
    evidence_ref = check.string(record, "evidence_ref", name)
    roundtrip_ref = check.non_placeholder_string(
        record,
        "roundtrip_ref",
        name,
        "the scratch-crate commit/restart/lookup transcript",
    )
    if (
        evidence_ref is not None
        and roundtrip_ref is not None
        and evidence_ref == roundtrip_ref
    ):
        check.errors.append(
            f"{name}: roundtrip_ref must be distinct from the package "
            "listing/evidence_ref; a package list alone is not a round-trip"
        )
    check.require(
        record.get("outcome") == "pass",
        f"{name}: outcome must be 'pass'",
    )
    check.require(
        record.get("crate_source") == "packaged",
        f"{name}: crate_source must be 'packaged'; a workspace path dependency "
        "does not test the crates.io contents",
    )
    crates = record.get("crates")
    if not isinstance(crates, list) or not all(isinstance(c, str) for c in crates):
        check.errors.append(f"{name}: crates must be an array of crate names")
    else:
        missing = sorted(set(PUBLISHED_CRATES) - set(crates))
        check.require(
            not missing,
            f"{name}: crates is missing {', '.join(missing)}",
        )
    checks = record.get("checks")
    if not isinstance(checks, dict):
        check.errors.append(f"{name}: checks must be an object")
    else:
        for step in ("package", "commit", "restart", "lookup"):
            check.require(
                checks.get(step) == "pass",
                f"{name}: checks.{step} must be 'pass'",
            )


def check_publish_preflight(record, check):
    name = "publish_preflight"
    check.binding(record, name)
    check.timestamp(record, "recorded_at", name, fresh=False)
    check.string(record, "evidence_ref", name)
    command = check.string(record, "command", name)
    if command is not None:
        check.require(
            command == PUBLISH_PREFLIGHT_COMMAND,
            f"{name}: command must be {PUBLISH_PREFLIGHT_COMMAND!r} "
            "(audit only, never executed)",
        )
    check.require(
        record.get("outcome") == "pass",
        f"{name}: outcome must be 'pass'; a blocked or failed dry-run is not "
        "passed",
    )
    crates = record.get("crates")
    if not isinstance(crates, dict):
        check.errors.append(f"{name}: crates must be an object keyed by crate name")
        return
    blocked_outcomes = {
        "blocked",
        "missing-package",
        "missing_package",
        "blocked-missing-package",
        "blocked_missing_package",
    }
    for crate in PUBLISHED_CRATES:
        entry = crates.get(crate)
        if not isinstance(entry, dict):
            check.errors.append(
                f"{name}: crates.{crate} must record the dry-run outcome"
            )
            continue
        outcome = entry.get("outcome")
        if outcome == "pass":
            continue
        if outcome in blocked_outcomes:
            reason = entry.get("reason")
            detail = (
                f" ({reason.strip()})"
                if isinstance(reason, str) and reason.strip()
                else ""
            )
            check.errors.append(
                f"{name}: crates.{crate} dry-run is blocked/not passed{detail}; "
                "missing-package prerequisite resolution is manual, and "
                "preflight never runs publish.sh"
            )
        elif outcome == "fail":
            check.errors.append(
                f"{name}: crates.{crate} dry-run failed; it is not passed"
            )
        else:
            check.errors.append(
                f"{name}: crates.{crate}.outcome must be 'pass', 'blocked' "
                "or 'fail'"
            )


def check_failpoint_matrix(record, check):
    name = "failpoint_matrix"
    check.binding(record, name)
    check.workflow_run(
        record, name, ".github/workflows/failpoints.yml", candidate_head=True
    )
    jobs = record.get("jobs")
    if not isinstance(jobs, dict):
        check.errors.append(f"{name}: jobs must be an object")
        return
    for label, aliases in FAILPOINT_JOB_ALIASES.items():
        present = [(key, jobs[key]) for key in aliases if key in jobs]
        if not present:
            check.errors.append(
                f"{name}: missing job {label!r}; the full ubuntu, macOS and "
                f"Windows matrix is required (accepted keys: {', '.join(aliases)})"
            )
            continue
        for job_name, job in present:
            if not isinstance(job, dict):
                check.errors.append(f"{name}: job {job_name!r} must be an object")
                continue
            check.require(
                job.get("skipped") is False,
                f"{name}: job {job_name!r} must explicitly record skipped=false",
            )
            check.require(
                job.get("conclusion") == "success",
                f"{name}: job {job_name!r} must have conclusion 'success'",
            )


def actual_plugin_versions(root):
    errors = []
    marketplace_path = root / ".claude-plugin/marketplace.json"
    plugin_path = root / "plugins/kindling-claude-code/.claude-plugin/plugin.json"
    try:
        marketplace = parse_json(marketplace_path.read_text(encoding="utf-8"))
        metadata_version = marketplace["metadata"]["version"]
        entry = next(
            plugin
            for plugin in marketplace["plugins"]
            if isinstance(plugin, dict) and plugin.get("name") == "kindling"
        )
        entry_version = entry["version"]
        if metadata_version != entry_version:
            errors.append(
                "plugin_upgrade: marketplace metadata.version and the kindling "
                "plugin entry version differ"
            )
    except (OSError, ValueError, KeyError, StopIteration, TypeError) as exc:
        errors.append(f"plugin_upgrade: cannot read {marketplace_path}: {exc}")
        metadata_version = None
        entry_version = None
    try:
        plugin = parse_json(plugin_path.read_text(encoding="utf-8"))
        plugin_version = plugin["version"]
    except (OSError, ValueError, KeyError, TypeError) as exc:
        errors.append(f"plugin_upgrade: cannot read {plugin_path}: {exc}")
        plugin_version = None
    return metadata_version, entry_version, plugin_version, errors


def check_plugin_upgrade(record, check, root):
    name = "plugin_upgrade"
    check.binding(record, name)
    check.timestamp(record, "recorded_at", name, fresh=False)
    check.string(record, "evidence_ref", name)
    check.require(
        record.get("binary_version") == check.version,
        f"{name}: binary_version must be the candidate version {check.version!r}",
    )
    plugin_version = check.string(record, "plugin_version", name)
    marketplace_version = check.string(record, "marketplace_version", name)
    if (
        plugin_version is not None
        and marketplace_version is not None
        and plugin_version != marketplace_version
    ):
        check.errors.append(
            f"{name}: plugin_version and marketplace_version must match"
        )
    metadata_version, entry_version, disk_plugin_version, disk_errors = (
        actual_plugin_versions(root)
    )
    check.errors.extend(disk_errors)
    if marketplace_version is not None:
        for value in (metadata_version, entry_version):
            if value is not None:
                check.require(
                    marketplace_version == value,
                    f"{name}: marketplace_version {marketplace_version!r} does "
                    f"not match the marketplace file ({value!r})",
                )
    if plugin_version is not None and disk_plugin_version is not None:
        check.require(
            plugin_version == disk_plugin_version,
            f"{name}: plugin_version {plugin_version!r} does not match "
            f"plugin.json ({disk_plugin_version!r})",
        )
    checks = record.get("checks")
    if not isinstance(checks, dict):
        check.errors.append(f"{name}: checks must be an object")
    else:
        for step in ("plugin_upgrade", "session_end", "compaction_or_resume"):
            check.require(
                checks.get(step) == "pass",
                f"{name}: checks.{step} must be 'pass' using the candidate "
                "binary and installed plugin",
            )


def check_docs_qualification(record, check):
    name = "docs_qualification"
    check.binding(record, name)
    check.timestamp(record, "observed_at", name, fresh=True)
    check.string(record, "checked_by", name)
    check.string(record, "evidence_ref", name)
    checks = record.get("checks")
    if not isinstance(checks, dict):
        check.errors.append(f"{name}: checks must be an object")
        return
    for step in DOC_CHECKS:
        check.require(
            checks.get(step) == "pass",
            f"{name}: checks.{step} must be 'pass'",
        )


def check_security_acceptance(record, check):
    name = "security_acceptance"
    check.binding(record, name)
    check.timestamp(record, "accepted_at", name, fresh=True)
    check.non_placeholder_string(
        record,
        "accepted_by",
        name,
        "the human who accepted the security review",
    )
    check.non_placeholder_string(
        record,
        "reference",
        name,
        "a protected human security-acceptance record "
        "(issue, PR, signed note, or review)",
    )
    check.require(
        record.get("decision") == "accepted",
        f"{name}: decision must be 'accepted'; hold, reject or missing blocks",
    )
    dispositions = record.get("dispositions")
    if not isinstance(dispositions, dict):
        check.errors.append(
            f"{name}: dispositions must be an object with an explicit human "
            "disposition for every GHSA and review area"
        )
        return
    required = [(key, key) for key in SECURITY_ADVISORIES] + list(
        SECURITY_REVIEW_TOPICS.items()
    )
    for key, label in required:
        item = dispositions.get(key)
        item_name = f"{name}: dispositions.{key}"
        if not isinstance(item, dict):
            check.errors.append(
                f"{item_name} is missing; an explicit human disposition and "
                f"protected reference are required for {label}"
            )
            continue
        disposition = item.get("disposition")
        if disposition in BLOCKING_DISPOSITIONS:
            check.errors.append(
                f"{item_name}.disposition is {disposition!r}; hold/reject "
                "blocks the release"
            )
        else:
            check.require(
                disposition in QUALIFYING_DISPOSITIONS,
                f"{item_name}.disposition must be 'accepted', 'remediated' "
                "or 'not-applicable'; hold, reject or missing blocks",
            )
        check.non_placeholder_string(
            item,
            "decided_by",
            item_name,
            f"the human who decided {label}",
        )
        check.non_placeholder_string(
            item,
            "rationale",
            item_name,
            "an explicit human rationale",
        )
        check.non_placeholder_string(
            item,
            "reference",
            item_name,
            "a protected human ledger reference",
        )


def check_josh_authorization(record, check):
    name = "josh_authorization"
    check.binding(record, name)
    check.timestamp(record, "authorized_at", name, fresh=True)
    authorized_by = check.non_placeholder_string(
        record, "authorized_by", name, "Josh"
    )
    check.non_placeholder_string(
        record,
        "reference",
        name,
        "Josh's protected owner-authorization record",
    )
    decision = record.get("decision")
    if decision == "hold":
        reason = record.get("hold_reason") or record.get("reference") or "no reason given"
        check.errors.append(f"{name}: release is on Josh hold: {reason}")
    else:
        check.require(
            decision == "authorized",
            f"{name}: decision must be 'authorized' (or 'hold' with a reason)",
        )
    if authorized_by is not None:
        check.require(
            authorized_by.strip().lower() == "josh",
            f"{name}: authorized_by must be Josh; publication cannot be "
            "authorized by automation or another maintainer",
        )


RECORD_CHECKS = {
    "candidate_build": lambda record, check, root: check_candidate_build(record, check),
    "ext4_gate": lambda record, check, root: check_ext4_gate(record, check),
    "local_checks": lambda record, check, root: check_local_checks(record, check),
    "apfs_report": lambda record, check, root: check_apfs_report(record, check),
    "packaged_crates_roundtrip": lambda record, check, root: check_packaged_roundtrip(
        record, check
    ),
    "publish_preflight": lambda record, check, root: check_publish_preflight(
        record, check
    ),
    "failpoint_matrix": lambda record, check, root: check_failpoint_matrix(record, check),
    "plugin_upgrade": check_plugin_upgrade,
    "docs_qualification": lambda record, check, root: check_docs_qualification(
        record, check
    ),
    "security_acceptance": lambda record, check, root: check_security_acceptance(
        record, check
    ),
    "josh_authorization": lambda record, check, root: check_josh_authorization(
        record, check
    ),
}


def parse_args(argv):
    parser = argparse.ArgumentParser(
        prog="release.py",
        description=(
            "Read-only Kindling release evidence preflight. The default and "
            "only implemented command is 'preflight'. It never builds, "
            "installs, fetches, publishes, cleans up, or runs evidence commands."
        ),
        epilog=(
            "Output is STRUCTURALLY VALID/UNVERIFIED, never release "
            "clearance. Built and qualified are reported separately; "
            "published and verified are manual/unimplemented. There is no "
            "enforcement integration with publish.sh or GitHub workflows, "
            "and the owner hold is not lifted."
        ),
    )
    parser.add_argument(
        "command",
        nargs="?",
        default="preflight",
        choices=("preflight",),
        help="stage to run (default: preflight)",
    )
    parser.add_argument(
        "--repo-root",
        default=str(pathlib.Path(__file__).resolve().parent.parent),
        help="repository worktree to inspect (default: the parent of scripts/)",
    )
    parser.add_argument(
        "--candidate",
        default="release-candidate.json",
        help="candidate JSON, relative to --repo-root unless absolute "
        "(default: release-candidate.json)",
    )
    parser.add_argument(
        "--evidence",
        default="release-evidence.json",
        help="evidence JSON, relative to --repo-root unless absolute "
        "(default: release-evidence.json)",
    )
    parser.add_argument(
        "--max-observation-age-days",
        type=int,
        default=DEFAULT_MAX_OBSERVATION_AGE_DAYS,
        metavar="DAYS",
        help=(
            "freshness window for external observations "
            f"(default: {DEFAULT_MAX_OBSERVATION_AGE_DAYS}); immutable test "
            "evidence has no wall-clock expiry but must match the exact "
            "candidate SHA and version"
        ),
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="emit one machine-readable result object on stdout",
    )
    args = parser.parse_args(argv)
    if not 1 <= args.max_observation_age_days <= 365:
        parser.error("--max-observation-age-days must be between 1 and 365")
    return args


def preflight(args):
    root = pathlib.Path(args.repo_root).resolve()
    candidate_path = resolve_path(root, args.candidate)
    evidence_path = resolve_path(root, args.evidence)
    errors = []

    try:
        candidate = load_json_object(candidate_path, "candidate")
    except EvidenceError as exc:
        raise EvidenceError(
            f"{exc}; create it with schema_version=1, candidate_sha set to the "
            "full 40-character lowercase commit SHA, and version set to X.Y.Z"
        ) from None
    if not has_exact_schema_version(candidate):
        errors.append("candidate: schema_version must be the integer 1")
    candidate_sha = candidate.get("candidate_sha")
    if not isinstance(candidate_sha, str) or not SHA_PATTERN.fullmatch(candidate_sha):
        errors.append(
            "candidate: candidate_sha must be the full 40-character lowercase "
            "hex commit SHA, not a branch, tag, or abbreviated SHA"
        )
        candidate_sha = None
    version = candidate.get("version")
    if not isinstance(version, str) or not VERSION_PATTERN.fullmatch(version):
        errors.append("candidate: version must be X.Y.Z with an optional prerelease")
        version = None

    if candidate_sha is not None:
        errors.extend(check_checkout(root, candidate_sha))
    version_errors = []
    if version is not None:
        version_errors = check_versions(root, version)
        errors.extend(version_errors)

    try:
        evidence = load_json_object(evidence_path, "evidence")
    except EvidenceError as exc:
        raise EvidenceError(
            f"{exc}; see "
            "docs/guides/release-runbook.md#evidence-preflight-read-only "
            "for the required records"
        ) from None
    if not has_exact_schema_version(evidence):
        errors.append("evidence: schema_version must be the integer 1")
    if candidate_sha is not None and evidence.get("candidate_sha") != candidate_sha:
        errors.append("evidence: candidate_sha must equal the candidate SHA")
    if version is not None and evidence.get("version") != version:
        errors.append("evidence: version must equal the candidate version")

    records = evidence.get("records")
    if not isinstance(records, dict):
        errors.append("evidence: records must be an object")
        records = {}

    now = datetime_module.datetime.now(datetime_module.timezone.utc)
    max_age = datetime_module.timedelta(days=args.max_observation_age_days)
    results = []
    record_names = [
        name for name in OPTIONAL_RECORDS if name in records
    ] + list(REQUIRED_RECORDS)
    for name in record_names:
        record = records.get(name)
        if not isinstance(record, dict):
            if name in REQUIRED_RECORDS:
                results.append((name, [f"{name}: required evidence record is missing"]))
            else:
                results.append(
                    (name, [f"{name}: optional record must be a JSON object when present"])
                )
            continue
        check = RecordCheck(candidate_sha, version, now, max_age)
        if candidate_sha is None or version is None:
            check.errors.append(f"{name}: cannot validate without a valid candidate")
        else:
            RECORD_CHECKS[name](record, check, root)
        results.append((name, check.errors))

    all_errors = list(errors)
    for name, record_errors in results:
        all_errors.extend(record_errors)

    build_result = next(
        (
            (name, record_errors)
            for name, record_errors in results
            if name == "candidate_build"
        ),
        None,
    )
    candidate_identity_valid = (
        candidate_sha is not None
        and version is not None
        and has_exact_schema_version(candidate)
        and has_exact_schema_version(evidence)
        and evidence.get("candidate_sha") == candidate_sha
        and evidence.get("version") == version
        and not version_errors
    )
    if build_result is None:
        built = "not-recorded"
    elif not candidate_identity_valid:
        built = "no"
    elif build_result[1]:
        built = "no"
    else:
        # Build evidence is independent of unrelated records. A valid
        # candidate_build still describes the rehearsal even when, for
        # example, local_checks fails; invalid candidate identity never does.
        built = "yes"
    qualified = not all_errors
    evidence_status = (
        "structurally-valid-unverified"
        if qualified
        else "structurally-invalid-unverified"
    )
    return {
        "candidate_sha": candidate_sha,
        "version": version,
        "status": "qualified" if qualified else "not_qualified",
        "evidence_status": evidence_status,
        "verification": "unverified",
        "interpretation": (
            "Local structural evidence only; not independently observed "
            "truth, human identity authentication, security acceptance "
            "authenticity, or release clearance. The owner hold remains "
            "until explicitly lifted."
        ),
        "stages": {
            "built": built,
            "qualified": "yes" if qualified else "no",
            "published": "manual/unimplemented",
            "verified": "manual/unimplemented",
        },
        "checks": [
            {"record": name, "ok": not record_errors, "errors": record_errors}
            for name, record_errors in results
        ],
        "errors": all_errors,
        "preflight_errors": errors,
    }


def print_human(result):
    if result["evidence_status"] == "structurally-valid-unverified":
        print("EVIDENCE STRUCTURALLY VALID / UNVERIFIED")
    else:
        print("EVIDENCE STRUCTURALLY INVALID / UNVERIFIED")
    print(
        "Local shape, freshness and candidate-binding checks only: this is "
        "not independently observed truth, human identity authentication, "
        "security acceptance authenticity, or release clearance."
    )
    print(
        f"candidate {result['version'] or '<invalid>'} "
        f"{result['candidate_sha'] or '<invalid>'}"
    )
    for check in result["checks"]:
        if check["ok"]:
            print(f"OK   {check['record']}")
        else:
            print(f"FAIL {check['record']}")
            for error in check["errors"]:
                print(f"     - {error}")
    for error in result["preflight_errors"]:
        print(f"FAIL {error}")
    stages = result["stages"]
    print(
        "stages: built={built} qualified={qualified} "
        "published={published} verified={verified}".format(**stages)
    )
    if result["status"] == "qualified":
        print(
            "QUALIFIED (reported local evidence only): required records are "
            "structurally valid and candidate-bound. This is not release "
            "authorization; the owner hold and candidate-specific Josh "
            "approval remain required. Publication and post-publish "
            "verification remain manual/unimplemented."
        )
    else:
        print(
            f"NOT QUALIFIED: {len(result['errors'])} problem(s). Fix the "
            "evidence or the candidate; do not tag, create or publish.",
            file=sys.stderr,
        )


def main(argv=None):
    args = parse_args(argv)
    try:
        result = preflight(args)
    except EvidenceError as exc:
        if args.json:
            print(json.dumps({"status": "error", "error": str(exc)}, indent=2))
        else:
            print(f"ERROR: {exc}", file=sys.stderr)
        return 1
    if args.json:
        print(json.dumps(result, indent=2, sort_keys=True))
    else:
        print_human(result)
    return 0 if result["status"] == "qualified" else 1


if __name__ == "__main__":
    sys.exit(main())
