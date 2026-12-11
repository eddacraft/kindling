#!/usr/bin/env python3
"""Synthetic fixture tests for scripts/release.py.

These tests create temporary git worktrees and JSON evidence only. They do not
run product builds, installs, network fetches, publication, or security tests.

Run with: python3 -m unittest discover -s scripts -p 'test_*.py' -v
"""

import copy
import datetime as datetime_module
import importlib.util
import json
import os
import pathlib
import subprocess
import sys
import tempfile
import unittest
import unittest.mock

SCRIPT = pathlib.Path(__file__).resolve().parent / "release.py"
TARGETS = [
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-gnu",
]
CRATES = [
    "kindling-types",
    "kindling-store",
    "kindling-provider",
    "kindling-service",
    "kindling-server",
    "kindling-client",
    "kindling-runtime",
    "eddacraft-kindling",
]
DOC_CHECKS = [
    "release_docs",
    "upgrade_notes",
    "daemon_restart",
    "bundle_compatibility",
    "macos_durability_caveat",
    "hosted_cli_reference",
    "hosted_install_guide",
    "readme_install",
]
SECURITY_ADVISORIES = [
    "GHSA-jx2j-p2x6-3fwr",
    "GHSA-r2h2-m43q-j62x",
    "GHSA-cm97-gg6r-7v24",
    "GHSA-5qfw-p5w5-5j9c",
]
SECURITY_REVIEW_TOPICS = [
    "url_redaction",
    "shell_assignment_redaction",
    "capture_truncation",
    "windows_path_acl",
    "credential_cleanup_ownership",
    "default_backlog_upgrade_transitions",
]
LOCAL_CHECKS = [
    "cargo_fmt",
    "cargo_clippy",
    "cargo_build",
    "cargo_test",
    "schema_sync",
    "pnpm_build",
    "pnpm_type_check",
    "pnpm_lint",
    "pnpm_test",
    "vsix_package",
    "release_docs",
]


def load_release_module():
    spec = importlib.util.spec_from_file_location("release_under_test", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def run_git(root, *args):
    result = subprocess.run(
        ["git", *args],
        cwd=root,
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        raise AssertionError(f"git {args} failed: {result.stderr}")
    return result.stdout.strip()


class ReleaseFixture:
    def __init__(self):
        self._tmp = tempfile.TemporaryDirectory()
        base = pathlib.Path(self._tmp.name)
        self.root = base / "repo"
        self.root.mkdir()
        self.candidate_path = base / "candidate.json"
        self.evidence_path = base / "evidence.json"
        self.now = datetime_module.datetime.now(datetime_module.timezone.utc)
        self._write_repo()
        run_git(self.root, "init", "-q")
        run_git(self.root, "add", ".")
        run_git(
            self.root,
            "-c",
            "user.name=Kindling Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "fixture candidate",
        )
        self.sha = run_git(self.root, "rev-parse", "HEAD")
        self.candidate = {
            "schema_version": 1,
            "candidate_sha": self.sha,
            "version": "0.5.0",
        }
        self.evidence = self.valid_evidence()

    def cleanup(self):
        self._tmp.cleanup()

    def _write(self, relative, text):
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def _write_repo(self):
        self._write(
            "Cargo.toml",
            '[workspace]\n\n[workspace.package]\nversion = "0.5.0"\n',
        )
        self._write("package.json", json.dumps({"version": "0.5.0"}) + "\n")
        self._write(
            "packages/kindling/package.json",
            json.dumps({"name": "@eddacraft/kindling", "version": "0.5.0"}) + "\n",
        )
        self._write(
            "packages/kindling-adapter-vscode/package.json",
            json.dumps(
                {"name": "@eddacraft/kindling-adapter-vscode", "version": "0.5.0"}
            )
            + "\n",
        )
        self._write(
            ".claude-plugin/marketplace.json",
            json.dumps(
                {
                    "metadata": {"version": "0.1.4"},
                    "plugins": [
                        {"name": "kindling", "version": "0.1.4"},
                    ],
                }
            )
            + "\n",
        )
        self._write(
            "plugins/kindling-claude-code/.claude-plugin/plugin.json",
            json.dumps({"name": "kindling", "version": "0.1.4"}) + "\n",
        )

    def timestamp(self, delta):
        return (self.now + delta).isoformat().replace("+00:00", "Z")

    def run_record(self, run_id=4100, head_sha=None):
        head_sha = head_sha or self.sha
        return {
            "repository": "eddacraft/kindling",
            "event": "workflow_dispatch",
            "run_id": run_id,
            "run_url": f"https://github.com/eddacraft/kindling/actions/runs/{run_id}",
            "head_sha": head_sha,
            "conclusion": "success",
            "observed_at": self.timestamp(datetime_module.timedelta(hours=-2)),
        }

    def security_dispositions(self):
        dispositions = {}
        keys = SECURITY_ADVISORIES + SECURITY_REVIEW_TOPICS
        for index, key in enumerate(keys):
            dispositions[key] = {
                "disposition": (
                    "accepted",
                    "remediated",
                    "not-applicable",
                )[index % 3],
                "decided_by": "Synthetic Security Reviewer",
                "rationale": (
                    "Synthetic fixture rationale; not real security evidence."
                ),
                "reference": (
                    f"https://example.invalid/protected-ledger/{key}"
                ),
            }
        return dispositions

    def valid_evidence(self):
        sha = self.sha
        version = "0.5.0"
        fresh = self.timestamp(datetime_module.timedelta(hours=-2))
        build = self.run_record(4101)
        build.update(
            {
                "candidate_sha": sha,
                "version": version,
                "workflow": ".github/workflows/release.yml",
                "artifacts_only": True,
                "targets": {target: "success" for target in TARGETS},
            }
        )
        apfs = self.run_record(4102, head_sha="a" * 40)
        apfs.pop("head_sha")
        apfs.update(
            {
                "candidate_sha": sha,
                "version": version,
                "workflow": ".github/workflows/apfs-benchmark.yml",
                "workflow_sha": "a" * 40,
                "workflow_ref": "refs/heads/main",
                "candidate_checkout_clean": True,
                "report_valid": True,
                "filesystem": "apfs",
                "durability_measured": True,
                "run_count": 5,
                "outcome": "not-applicable",
                "power_loss_proof": False,
            }
        )
        failpoints = self.run_record(4103)
        failpoints.update(
            {
                "candidate_sha": sha,
                "version": version,
                "workflow": ".github/workflows/failpoints.yml",
                "jobs": {
                    "ubuntu": {"conclusion": "success", "skipped": False},
                    "macos": {"conclusion": "success", "skipped": False},
                    "windows-tcp": {"conclusion": "success", "skipped": False},
                },
            }
        )
        return {
            "schema_version": 1,
            "candidate_sha": sha,
            "version": version,
            "records": {
                "candidate_build": build,
                "ext4_gate": {
                    "candidate_sha": sha,
                    "version": version,
                    "recorded_at": fresh,
                    "evidence_ref": "ENGINEERING-HISTORY.md#050-ext4-gate",
                    "command": (
                        "cargo run -p kindling-bench --release -- --profile "
                        "standard --only-group keyed-durable --runs 5 "
                        "--data-dir /mnt/ext4/kindling"
                    ),
                    "filesystem": "ext4",
                    "durability_measured": True,
                    "outcome": "pass",
                    "runs": 5,
                    "median_p95_us": {
                        "ordinary-append-mixed": 468.8,
                        "keyed-append-replay": 229.2,
                    },
                },
                "local_checks": {
                    "candidate_sha": sha,
                    "version": version,
                    "recorded_at": fresh,
                    "evidence_ref": "scratch/local-checks.log",
                    "checks": {name: "pass" for name in LOCAL_CHECKS},
                },
                "apfs_report": apfs,
                "packaged_crates_roundtrip": {
                    "candidate_sha": sha,
                    "version": version,
                    "recorded_at": fresh,
                    "evidence_ref": "scratch/package-roundtrip.log",
                    "roundtrip_ref": (
                        "scratch/package-roundtrip-commit-restart-lookup.log"
                    ),
                    "outcome": "pass",
                    "crate_source": "packaged",
                    "crates": CRATES,
                    "checks": {
                        "package": "pass",
                        "commit": "pass",
                        "restart": "pass",
                        "lookup": "pass",
                    },
                },
                "publish_preflight": {
                    "candidate_sha": sha,
                    "version": version,
                    "recorded_at": fresh,
                    "evidence_ref": "scratch/publish-preflight.log",
                    "command": "DRY_RUN=1 scripts/publish.sh",
                    "outcome": "pass",
                    "crates": {
                        crate: {"outcome": "pass"} for crate in CRATES
                    },
                },
                "failpoint_matrix": failpoints,
                "plugin_upgrade": {
                    "candidate_sha": sha,
                    "version": version,
                    "recorded_at": fresh,
                    "evidence_ref": "scratch/plugin-upgrade.log",
                    "binary_version": version,
                    "plugin_version": "0.1.4",
                    "marketplace_version": "0.1.4",
                    "checks": {
                        "plugin_upgrade": "pass",
                        "session_end": "pass",
                        "compaction_or_resume": "pass",
                    },
                },
                "docs_qualification": {
                    "candidate_sha": sha,
                    "version": version,
                    "observed_at": fresh,
                    "checked_by": "Release Maintainer",
                    "evidence_ref": "scratch/docs-qualification.md",
                    "checks": {name: "pass" for name in DOC_CHECKS},
                },
                "security_acceptance": {
                    "candidate_sha": sha,
                    "version": version,
                    "accepted_at": fresh,
                    "accepted_by": "Synthetic Security Reviewer",
                    "reference": (
                        "https://example.invalid/protected-ledger/"
                        "security-acceptance"
                    ),
                    "decision": "accepted",
                    "dispositions": self.security_dispositions(),
                },
                "josh_authorization": {
                    "candidate_sha": sha,
                    "version": version,
                    "authorized_at": fresh,
                    "authorized_by": "Josh",
                    "decision": "authorized",
                    "reference": (
                        "https://example.invalid/protected-ledger/"
                        "josh-authorization"
                    ),
                },
            },
        }

    def write_inputs(self, candidate=True, evidence=True):
        if candidate:
            self.candidate_path.write_text(
                json.dumps(self.candidate), encoding="utf-8"
            )
        if evidence:
            self.evidence_path.write_text(
                json.dumps(self.evidence), encoding="utf-8"
            )

    def run_preflight(self, *extra, candidate=True, evidence=True, json_output=True):
        self.write_inputs(candidate=candidate, evidence=evidence)
        command = [
            sys.executable,
            str(SCRIPT),
            "--repo-root",
            str(self.root),
            "--candidate",
            str(self.candidate_path),
            "--evidence",
            str(self.evidence_path),
        ]
        if json_output:
            command.append("--json")
        command.extend(extra)
        return subprocess.run(
            command,
            capture_output=True,
            text=True,
            check=False,
        )

    def assert_fails(self, result, *needles):
        if result.returncode != 1:
            raise AssertionError(result.stdout + result.stderr)
        payload = json.loads(result.stdout)
        if payload["status"] != "not_qualified":
            raise AssertionError(payload)
        combined = "\n".join(payload["errors"])
        for needle in needles:
            if needle not in combined:
                raise AssertionError(f"{needle!r} not in {combined!r}")
        return payload

class ReleasePreflightTests(unittest.TestCase):
    def setUp(self):
        self.fixture = ReleaseFixture()
        self.addCleanup(self.fixture.cleanup)

    def test_help_succeeds_without_candidate_or_evidence(self):
        result = subprocess.run(
            [sys.executable, str(SCRIPT), "--help"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Read-only Kindling release evidence preflight", result.stdout)
        self.assertIn("never builds", result.stdout)
        self.assertIn("manual/unimplemented", result.stdout)

    def test_absent_candidate_fails_actionably(self):
        result = self.fixture.run_preflight(candidate=False, evidence=False)
        self.assertEqual(result.returncode, 1)
        payload = json.loads(result.stdout)
        self.assertEqual(payload["status"], "error")
        self.assertIn("candidate file not found", payload["error"])
        self.assertIn("40-character lowercase", payload["error"])

    def test_absent_evidence_fails_actionably(self):
        result = self.fixture.run_preflight(evidence=False)
        self.assertEqual(result.returncode, 1)
        payload = json.loads(result.stdout)
        self.assertEqual(payload["status"], "error")
        self.assertIn("evidence file not found", payload["error"])
        self.assertIn(
            "release-runbook.md#evidence-preflight-read-only", payload["error"]
        )

    def test_valid_evidence_qualifies_without_claiming_publication(self):
        result = self.fixture.run_preflight()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        payload = json.loads(result.stdout)
        self.assertEqual(payload["status"], "qualified")
        self.assertEqual(
            payload["evidence_status"], "structurally-valid-unverified"
        )
        self.assertEqual(payload["verification"], "unverified")
        self.assertIn("not independently observed truth", payload["interpretation"])
        self.assertEqual(
            payload["stages"],
            {
                "built": "yes",
                "qualified": "yes",
                "published": "manual/unimplemented",
                "verified": "manual/unimplemented",
            },
        )
        self.assertTrue(all(check["ok"] for check in payload["checks"]))

    def test_human_output_reports_qualified(self):
        result = self.fixture.run_preflight(json_output=False)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("EVIDENCE STRUCTURALLY VALID / UNVERIFIED", result.stdout)
        self.assertIn("not independently observed truth", result.stdout)
        self.assertIn("QUALIFIED", result.stdout)
        self.assertIn("remain manual", result.stdout)

    def test_abbreviated_candidate_sha_is_rejected(self):
        self.fixture.candidate["candidate_sha"] = self.fixture.sha[:12]
        result = self.fixture.run_preflight()
        payload = self.fixture.assert_fails(result, "full 40-character lowercase")
        self.assertIsNone(payload["candidate_sha"])

    def test_candidate_must_be_current_head(self):
        self.fixture.candidate["candidate_sha"] = "0" * 40
        self.fixture.evidence["candidate_sha"] = "0" * 40
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "HEAD is", "expected the full candidate SHA")

    def test_dirty_tracked_tree_is_rejected(self):
        (self.fixture.root / "Cargo.toml").write_text(
            '[workspace]\n\n[workspace.package]\nversion = "0.5.1"\n',
            encoding="utf-8",
        )
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "tracked working tree is dirty")

    def test_candidate_version_must_match_every_manifest(self):
        self.fixture.candidate["version"] = "0.5.1"
        self.fixture.evidence["version"] = "0.5.1"
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(
            result, "Cargo.toml workspace version", "package.json"
        )

    def test_every_record_is_bound_to_the_candidate(self):
        self.fixture.evidence["records"]["ext4_gate"]["candidate_sha"] = "f" * 40
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "ext4_gate: candidate_sha must be")

    def test_missing_required_record_fails_closed(self):
        del self.fixture.evidence["records"]["security_acceptance"]
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(
            result, "security_acceptance: required evidence record is missing"
        )

    def test_missing_optional_build_record_is_not_recorded(self):
        del self.fixture.evidence["records"]["candidate_build"]
        result = self.fixture.run_preflight()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        payload = json.loads(result.stdout)
        self.assertEqual(payload["status"], "qualified")
        self.assertEqual(payload["stages"]["built"], "not-recorded")

    def test_invalid_optional_build_record_fails_closed(self):
        self.fixture.evidence["records"]["candidate_build"]["targets"][TARGETS[0]] = (
            "failure"
        )
        result = self.fixture.run_preflight()
        payload = self.fixture.assert_fails(result, "must be 'success'")
        self.assertEqual(payload["stages"]["built"], "no")

    def test_stale_external_observation_fails(self):
        self.fixture.evidence["records"]["failpoint_matrix"]["observed_at"] = (
            self.fixture.timestamp(datetime_module.timedelta(days=-8))
        )
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "failpoint_matrix: observed_at is stale")

    def test_freshness_window_is_explicit_and_configurable(self):
        self.fixture.evidence["records"]["failpoint_matrix"]["observed_at"] = (
            self.fixture.timestamp(datetime_module.timedelta(days=-8))
        )
        result = self.fixture.run_preflight("--max-observation-age-days", "10")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_immutable_test_evidence_has_no_wall_clock_expiry(self):
        old = self.fixture.timestamp(datetime_module.timedelta(days=-90))
        self.fixture.evidence["records"]["ext4_gate"]["recorded_at"] = old
        self.fixture.evidence["records"]["packaged_crates_roundtrip"][
            "recorded_at"
        ] = old
        self.fixture.evidence["records"]["plugin_upgrade"]["recorded_at"] = old
        result = self.fixture.run_preflight()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_future_observation_fails(self):
        self.fixture.evidence["records"]["security_acceptance"]["accepted_at"] = (
            self.fixture.timestamp(datetime_module.timedelta(hours=2))
        )
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(
            result, "security_acceptance: accepted_at is in the future"
        )

    def test_ext4_gate_requires_ext4_durability_and_budget(self):
        mutations = [
            ("filesystem", "apfs", "filesystem must be 'ext4'"),
            ("durability_measured", False, "durability_measured must be true"),
            ("outcome", "fail", "outcome must be 'pass'"),
            ("runs", 4, "runs must be 5"),
        ]
        for key, value, message in mutations:
            with self.subTest(key=key):
                evidence = copy.deepcopy(self.fixture.evidence)
                evidence["records"]["ext4_gate"][key] = value
                self.fixture.evidence = evidence
                result = self.fixture.run_preflight()
                self.fixture.assert_fails(result, message)
        evidence = copy.deepcopy(self.fixture.evidence)
        evidence["records"]["ext4_gate"]["median_p95_us"][
            "ordinary-append-mixed"
        ] = 1000
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "below 1000 microseconds")

    def test_apfs_report_is_report_only_and_not_power_loss_proof(self):
        for key, value, message in [
            ("outcome", "pass", "must be 'not-applicable'"),
            ("power_loss_proof", True, "power_loss_proof must be false"),
            ("run_count", 4, "run_count must be 5"),
            (
                "candidate_checkout_clean",
                False,
                "candidate_checkout_clean must be true",
            ),
        ]:
            with self.subTest(key=key):
                evidence = copy.deepcopy(self.fixture.evidence)
                evidence["records"]["apfs_report"][key] = value
                self.fixture.evidence = evidence
                result = self.fixture.run_preflight()
                self.fixture.assert_fails(result, message)

    def test_failpoint_matrix_requires_manual_full_final_commit_matrix(self):
        evidence = copy.deepcopy(self.fixture.evidence)
        del evidence["records"]["failpoint_matrix"]["jobs"]["windows-tcp"]
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "missing job 'windows-tcp'")

        evidence = copy.deepcopy(self.fixture.evidence)
        evidence["records"]["failpoint_matrix"]["jobs"]["macos"]["skipped"] = True
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "skipped=false")

        evidence = copy.deepcopy(self.fixture.evidence)
        evidence["records"]["failpoint_matrix"]["event"] = "push"
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "workflow_dispatch")

        evidence = copy.deepcopy(self.fixture.evidence)
        evidence["records"]["failpoint_matrix"]["head_sha"] = "b" * 40
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "is not the candidate")

    def test_failpoint_matrix_accepts_actions_job_names(self):
        self.fixture.evidence["records"]["failpoint_matrix"]["jobs"] = {
            "failpoints (ubuntu-latest)": {
                "conclusion": "success",
                "skipped": False,
            },
            "failpoints (macos-latest)": {
                "conclusion": "success",
                "skipped": False,
            },
            "failpoints (windows tcp)": {
                "conclusion": "success",
                "skipped": False,
            },
        }
        result = self.fixture.run_preflight()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_packaged_roundtrip_requires_all_crates_and_steps(self):
        evidence = copy.deepcopy(self.fixture.evidence)
        evidence["records"]["packaged_crates_roundtrip"]["crates"].remove(
            "kindling-runtime"
        )
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "kindling-runtime")

        evidence = copy.deepcopy(self.fixture.evidence)
        evidence["records"]["packaged_crates_roundtrip"]["checks"]["lookup"] = "fail"
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "checks.lookup must be 'pass'")

        evidence = copy.deepcopy(self.fixture.evidence)
        evidence["records"]["packaged_crates_roundtrip"]["crate_source"] = "workspace"
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "crate_source must be 'packaged'")

    def test_plugin_versions_and_upgrade_checks_are_required(self):
        evidence = copy.deepcopy(self.fixture.evidence)
        evidence["records"]["plugin_upgrade"]["plugin_version"] = "9.9.9"
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "does not match plugin.json")

        evidence = copy.deepcopy(self.fixture.evidence)
        evidence["records"]["plugin_upgrade"]["checks"]["session_end"] = "skipped"
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "checks.session_end must be 'pass'")

    def test_docs_qualification_requires_upgrade_and_hosted_docs(self):
        evidence = copy.deepcopy(self.fixture.evidence)
        del evidence["records"]["docs_qualification"]["checks"][
            "macos_durability_caveat"
        ]
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "checks.macos_durability_caveat")

    def test_security_acceptance_requires_a_human_reference(self):
        for key in ("accepted_by", "reference"):
            with self.subTest(key=key):
                evidence = copy.deepcopy(self.fixture.evidence)
                evidence["records"]["security_acceptance"][key] = ""
                self.fixture.evidence = evidence
                result = self.fixture.run_preflight()
                self.fixture.assert_fails(result, f"security_acceptance: {key}")

    def test_security_acceptance_rejects_placeholder(self):
        self.fixture.evidence["records"]["security_acceptance"]["accepted_by"] = "CI"
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "not a placeholder")

    def test_josh_hold_blocks_release(self):
        self.fixture.evidence["records"]["josh_authorization"].update(
            {"decision": "hold", "hold_reason": "awaiting final security review"}
        )
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "release is on Josh hold")

    def test_josh_authorization_cannot_be_delegated_to_automation(self):
        self.fixture.evidence["records"]["josh_authorization"]["authorized_by"] = (
            "release-bot"
        )
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "authorized_by must be Josh")

    def test_evidence_commands_are_never_executed(self):
        marker = pathlib.Path(self.fixture._tmp.name) / "executed"
        self.fixture.evidence["records"]["ext4_gate"]["command"] = f"touch {marker}"
        self.fixture.evidence["records"]["ext4_gate"]["evidence_ref"] = (
            f"$(touch {marker})"
        )
        result = self.fixture.run_preflight()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse(marker.exists(), "evidence data was executed as a command")

    def test_invalid_json_fails_actionably(self):
        self.fixture.candidate_path.write_text("{not json", encoding="utf-8")
        result = self.fixture.run_preflight(candidate=False, evidence=False)
        self.assertEqual(result.returncode, 1)
        payload = json.loads(result.stdout)
        self.assertEqual(payload["status"], "error")
        self.assertIn("not readable JSON", payload["error"])


    def test_duplicate_json_keys_are_rejected_for_candidate_and_evidence(self):
        self.fixture.candidate_path.write_text(
            '{"schema_version": 1, "schema_version": 1, '
            f'"candidate_sha": "{self.fixture.sha}", "version": "0.5.0"}}',
            encoding="utf-8",
        )
        result = self.fixture.run_preflight(candidate=False, evidence=False)
        self.assertEqual(result.returncode, 1)
        payload = json.loads(result.stdout)
        self.assertEqual(payload["status"], "error")
        self.assertIn("duplicate JSON key 'schema_version'", payload["error"])

        for label, mutate in (
            (
                "top-level",
                lambda text: text.replace(
                    '"schema_version": 1,',
                    '"schema_version": 1, "schema_version": 1,',
                    1,
                ),
            ),
            (
                "nested",
                lambda text: text.replace(
                    '"outcome": "pass",',
                    '"outcome": "pass", "outcome": "pass",',
                    1,
                ),
            ),
        ):
            with self.subTest(location=label):
                self.fixture.evidence_path.write_text(
                    mutate(json.dumps(self.fixture.evidence)), encoding="utf-8"
                )
                result = self.fixture.run_preflight(
                    candidate=True, evidence=False
                )
                self.assertEqual(result.returncode, 1)
                payload = json.loads(result.stdout)
                self.assertEqual(payload["status"], "error")
                self.assertIn("duplicate JSON key", payload["error"])

    def test_duplicate_json_keys_are_rejected_in_manifests(self):
        (self.fixture.root / "package.json").write_text(
            '{"version": "0.5.0", "version": "0.5.0"}\n', encoding="utf-8"
        )
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "duplicate JSON key 'version'")

        (self.fixture.root / "package.json").write_text(
            json.dumps({"version": "0.5.0"}) + "\n", encoding="utf-8"
        )
        (self.fixture.root / ".claude-plugin/marketplace.json").write_text(
            '{"metadata": {"version": "0.1.4", "version": "0.1.4"}, '
            '"plugins": [{"name": "kindling", "version": "0.1.4"}]}',
            encoding="utf-8",
        )
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "duplicate JSON key 'version'")

    def test_schema_version_must_be_integer_exactly_one(self):
        for value in (True, 1.0, "1", 2):
            with self.subTest(document="candidate", value=value):
                candidate = copy.deepcopy(self.fixture.candidate)
                candidate["schema_version"] = value
                self.fixture.candidate = candidate
                result = self.fixture.run_preflight()
                self.fixture.assert_fails(
                    result, "candidate: schema_version must be the integer 1"
                )
        for value in (False, 1.0, "1", 0):
            with self.subTest(document="evidence", value=value):
                evidence = copy.deepcopy(self.fixture.evidence)
                evidence["schema_version"] = value
                self.fixture.evidence = evidence
                result = self.fixture.run_preflight()
                self.fixture.assert_fails(
                    result, "evidence: schema_version must be the integer 1"
                )

    def test_security_acceptance_requires_accepted_decision(self):
        for decision in ("hold", "reject", "rejected", "accepted "):
            with self.subTest(decision=decision):
                evidence = copy.deepcopy(self.fixture.evidence)
                evidence["records"]["security_acceptance"]["decision"] = decision
                self.fixture.evidence = evidence
                result = self.fixture.run_preflight()
                self.fixture.assert_fails(
                    result, "security_acceptance: decision must be 'accepted'"
                )

    def test_security_requires_disposition_for_every_advisory_and_topic(self):
        for key in SECURITY_ADVISORIES + SECURITY_REVIEW_TOPICS:
            with self.subTest(scope=key):
                evidence = copy.deepcopy(self.fixture.evidence)
                del evidence["records"]["security_acceptance"]["dispositions"][
                    key
                ]
                self.fixture.evidence = evidence
                result = self.fixture.run_preflight()
                self.fixture.assert_fails(
                    result,
                    f"security_acceptance: dispositions.{key} is missing",
                    "explicit human disposition",
                )

    def test_security_disposition_must_be_qualifying_and_human(self):
        for disposition in ("hold", "reject", "rejected"):
            with self.subTest(disposition=disposition):
                evidence = copy.deepcopy(self.fixture.evidence)
                evidence["records"]["security_acceptance"]["dispositions"][
                    SECURITY_ADVISORIES[0]
                ]["disposition"] = disposition
                self.fixture.evidence = evidence
                result = self.fixture.run_preflight()
                self.fixture.assert_fails(result, "hold/reject blocks")

        evidence = copy.deepcopy(self.fixture.evidence)
        del evidence["records"]["security_acceptance"]["dispositions"][
            SECURITY_ADVISORIES[0]
        ]["disposition"]
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "hold, reject or missing blocks")

        for key in ("decided_by", "rationale", "reference"):
            with self.subTest(field=key):
                evidence = copy.deepcopy(self.fixture.evidence)
                evidence["records"]["security_acceptance"]["dispositions"][
                    SECURITY_REVIEW_TOPICS[0]
                ][key] = "TBD"
                self.fixture.evidence = evidence
                result = self.fixture.run_preflight()
                self.fixture.assert_fails(result, "not a placeholder")

    def test_security_dispositions_inherit_candidate_binding(self):
        # Dispositions intentionally carry no second SHA/version. The enclosing
        # acceptance is bound once, so mutating the enclosing binding fails.
        evidence = copy.deepcopy(self.fixture.evidence)
        for key, disposition in evidence["records"]["security_acceptance"][
            "dispositions"
        ].items():
            self.assertNotIn("candidate_sha", disposition)
            self.assertNotIn("version", disposition)
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

        self.fixture.evidence["records"]["security_acceptance"][
            "candidate_sha"
        ] = "f" * 40
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(
            result, "security_acceptance: candidate_sha must be"
        )

    def test_local_checks_are_required_and_must_pass(self):
        base = copy.deepcopy(self.fixture.evidence)
        evidence = copy.deepcopy(base)
        del evidence["records"]["local_checks"]
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(
            result, "local_checks: required evidence record is missing"
        )

        for check_name in LOCAL_CHECKS:
            with self.subTest(check=check_name):
                evidence = copy.deepcopy(base)
                evidence["records"]["local_checks"]["checks"][check_name] = "fail"
                self.fixture.evidence = evidence
                result = self.fixture.run_preflight()
                self.fixture.assert_fails(
                    result,
                    f"local_checks: checks.{check_name} must be 'pass'",
                )

    def test_publish_preflight_blocks_missing_package_prerequisites(self):
        base = copy.deepcopy(self.fixture.evidence)
        evidence = copy.deepcopy(base)
        del evidence["records"]["publish_preflight"]
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(
            result, "publish_preflight: required evidence record is missing"
        )

        evidence = copy.deepcopy(base)
        evidence["records"]["publish_preflight"]["crates"][
            "kindling-store"
        ] = {"outcome": "blocked", "reason": "missing-package"}
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(
            result,
            "dry-run is blocked/not passed (missing-package)",
            "prerequisite resolution is manual",
            "preflight never runs publish.sh",
        )

        evidence = copy.deepcopy(base)
        evidence["records"]["publish_preflight"]["crates"][
            "kindling-store"
        ] = {"outcome": "fail"}
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "dry-run failed; it is not passed")

        evidence = copy.deepcopy(base)
        evidence["records"]["publish_preflight"]["outcome"] = "blocked"
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(
            result, "publish_preflight: outcome must be 'pass'"
        )

    def test_publish_preflight_command_is_never_executed(self):
        marker = pathlib.Path(self.fixture._tmp.name) / "publish-executed"
        evidence = copy.deepcopy(self.fixture.evidence)
        evidence["records"]["publish_preflight"]["command"] = f"touch {marker}"
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(
            result,
            "publish_preflight: command must be 'DRY_RUN=1 scripts/publish.sh'",
            "never executed",
        )
        self.assertFalse(marker.exists(), "publish preflight command was executed")

    def test_package_list_alone_is_not_a_roundtrip(self):
        evidence = copy.deepcopy(self.fixture.evidence)
        del evidence["records"]["packaged_crates_roundtrip"]["roundtrip_ref"]
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(
            result, "packaged_crates_roundtrip: roundtrip_ref"
        )

        evidence = copy.deepcopy(self.fixture.evidence)
        evidence["records"]["packaged_crates_roundtrip"]["roundtrip_ref"] = (
            evidence["records"]["packaged_crates_roundtrip"]["evidence_ref"]
        )
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(
            result, "package list alone is not a round-trip"
        )

    def test_apfs_controller_ref_is_main_or_human_approved_immutable(self):
        base = copy.deepcopy(self.fixture.evidence)
        evidence = copy.deepcopy(base)
        evidence["records"]["apfs_report"]["workflow_ref"] = "refs/heads/feature"
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(
            result, "apfs_report: workflow_ref must be 'refs/heads/main'"
        )

        evidence = copy.deepcopy(base)
        evidence["records"]["apfs_report"]["workflow_ref"] = (
            "eddacraft/kindling/.github/workflows/apfs-benchmark.yml"
            "@refs/heads/main"
        )
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

        evidence = copy.deepcopy(base)
        evidence["records"]["apfs_report"].update(
            {
                "workflow_ref": "refs/heads/feature",
                "controller_evidence": {
                    "ref": "refs/heads/feature",
                    "approved_by": "Synthetic Maintainer",
                    "reference": (
                        "https://example.invalid/protected-ledger/controller"
                    ),
                },
            }
        )
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(result, "must be an immutable 40-hex commit")

        evidence = copy.deepcopy(base)
        evidence["records"]["apfs_report"].update(
            {
                "workflow_ref": "refs/tags/controller-1",
                "controller_evidence": {
                    "ref": "refs/tags/controller-1",
                    "approved_by": "Synthetic Maintainer",
                    "reference": (
                        "https://example.invalid/protected-ledger/controller"
                    ),
                },
            }
        )
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

        evidence = copy.deepcopy(base)
        evidence["records"]["apfs_report"]["workflow_ref"] = (
            "eddacraft/kindling/.github/workflows/apfs-benchmark.yml"
            "@refs/heads/main"
        )
        evidence["records"]["apfs_report"]["candidate_ref"] = "refs/heads/main"
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        self.fixture.assert_fails(
            result, "candidate_ref must be distinct from the controller"
        )

    def test_josh_reference_rejects_placeholders(self):
        for value in ("TBD", "CI", "none"):
            with self.subTest(value=value):
                evidence = copy.deepcopy(self.fixture.evidence)
                evidence["records"]["josh_authorization"]["reference"] = value
                self.fixture.evidence = evidence
                result = self.fixture.run_preflight()
                self.fixture.assert_fails(
                    result,
                    "josh_authorization: reference must be",
                    "not a placeholder",
                )

    def test_built_reflects_candidate_build_independently(self):
        evidence = copy.deepcopy(self.fixture.evidence)
        evidence["records"]["local_checks"]["checks"]["cargo_test"] = "fail"
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        payload = self.fixture.assert_fails(
            result, "local_checks: checks.cargo_test must be 'pass'"
        )
        self.assertEqual(payload["stages"]["built"], "yes")
        self.assertEqual(payload["stages"]["qualified"], "no")

        candidate = copy.deepcopy(self.fixture.candidate)
        candidate["version"] = "not-a-version"
        evidence = copy.deepcopy(self.fixture.evidence)
        evidence["version"] = "not-a-version"
        self.fixture.candidate = candidate
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        payload = self.fixture.assert_fails(
            result, "candidate: version must be X.Y.Z"
        )
        self.assertEqual(payload["stages"]["built"], "no")

    def test_built_requires_valid_enclosing_identity(self):
        evidence = copy.deepcopy(self.fixture.evidence)
        evidence["candidate_sha"] = "f" * 40
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        payload = self.fixture.assert_fails(
            result, "evidence: candidate_sha must equal the candidate SHA"
        )
        self.assertEqual(payload["stages"]["built"], "no")

        evidence = copy.deepcopy(self.fixture.evidence)
        evidence["version"] = "9.9.9"
        self.fixture.evidence = evidence
        result = self.fixture.run_preflight()
        payload = self.fixture.assert_fails(
            result, "evidence: version must equal the candidate version"
        )
        self.assertEqual(payload["stages"]["built"], "no")

    def test_git_reads_disable_optional_locks(self):
        release = load_release_module()
        completed = subprocess.CompletedProcess([], 0, "", "")
        with unittest.mock.patch.dict(
            os.environ,
            {
                "GIT_DIR": "/must/not/be/used",
                "GIT_WORK_TREE": "/must/not/be/used",
                "GIT_OPTIONAL_LOCKS": "1",
            },
        ):
            with unittest.mock.patch.object(
                release.subprocess, "run", return_value=completed
            ) as run:
                release.run_git(self.fixture.root, "status", "--porcelain")
        env = run.call_args.kwargs["env"]
        self.assertEqual(env["GIT_OPTIONAL_LOCKS"], "0")
        self.assertNotIn("GIT_DIR", env)
        self.assertNotIn("GIT_WORK_TREE", env)


if __name__ == "__main__":
    unittest.main()
