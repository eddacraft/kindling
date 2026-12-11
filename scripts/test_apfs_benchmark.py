#!/usr/bin/env python3
"""Focused tests for the trusted APFS report controller.

Run with: python3 -m unittest discover -s scripts -p 'test_*.py' -v
"""

import copy
import json
import os
import pathlib
import plistlib
import tempfile
import unittest
from unittest import mock

import apfs_benchmark as apfs

CANDIDATE = "e50f9489a2c3fdd2d8a0bd4b4f00b7591cfff0ca"
WORKFLOW = "e2e4bb0267afefecadf846690a8535d4b7137b8b"
REPOSITORY = "eddacraft/kindling"


def latency(p95=500.0, p99=750.0, samples=100):
    return {
        "samples": samples,
        "minUs": 1.0,
        "meanUs": p95 / 2.0,
        "p50Us": p95 / 2.0,
        "p95Us": p95,
        "p99Us": p99,
        "maxUs": p99 + 100.0,
        "operationsPerSecond": 1000.0,
    }


def metric(name, p95=500.0, p99=750.0, samples=100):
    return {
        "name": name,
        "operationCount": samples,
        "rowsProcessed": None,
        "latency": latency(p95, p99, samples),
    }


def make_run(ordinary_p95=500.0, replay_p95=300.0, ordinary_p99=750.0):
    metrics = [
        metric("ordinary-append-mixed", ordinary_p95, ordinary_p99),
        metric("keyed-append-mixed", 400.0, 600.0),
        metric("keyed-append-replay", replay_p95, replay_p95 + 50.0),
    ]
    metrics += [
        metric(name, 1000.0 + index, 2000.0 + index)
        for index, name in enumerate(sorted(apfs.REQUIRED_METRICS - {m["name"] for m in metrics}))
    ]
    return {
        "name": apfs.KEYED_GROUP,
        "description": "fixture",
        "metrics": metrics,
        "resources": {
            "platform": "macos",
            "available": False,
            "measurementScope": "in-process",
            "rssStartMib": None,
            "rssEndMib": None,
            "peakRssMib": None,
            "rssGrowthMib": None,
            "peakRssOverStartMib": None,
            "threadsStart": None,
            "peakThreads": None,
            "peakThreadsOverStart": None,
            "fileDescriptorsStart": None,
            "peakFileDescriptors": None,
            "peakFileDescriptorsOverStart": None,
            "cpuCores": None,
            "readBytes": None,
            "writeBytes": None,
            "logicalReadBytes": None,
            "logicalWriteBytes": None,
        },
        "storageBytes": 4096,
        "spoolBytes": 0,
        "durability": {
            "filesystem": "apfs",
            "synchronous": apfs.SYNCHRONOUS,
            "fullfsync": True,
            "checkpointFullfsync": True,
            "durabilityMeasured": True,
        },
    }


def make_report(runs=None):
    runs = runs or [
        make_run(ordinary_p95=400.0 + index, ordinary_p99=700.0 + index)
        for index in range(5)
    ]
    checks = []
    for name in apfs.GATE_METRICS:
        values = [
            next(m for m in run["metrics"] if m["name"] == name)["latency"]["p95Us"]
            for run in runs
        ]
        middle = apfs.median(values)
        checks.append(
            {
                "metric": name,
                "medianP95Us": middle,
                "runP95Us": values,
                "passed": middle < apfs.P95_BUDGET_US,
            }
        )
    return {
        "schemaVersion": 1,
        "generatedAtEpochMs": 1765372800000,
        "profile": {
            "name": "standard",
            "coldStarts": 10,
            "warmupOperations": 100,
            "writeOperations": 2000,
            "seedObservations": 20000,
            "readRepetitions": 5,
            "pageLimit": 500,
            "concurrentWriters": 8,
            "writesPerTask": 500,
            "spoolOperations": 1000,
            "keyedWindowMs": 10000,
            "keyedReplays": 2000,
            "keyedSaturatedOperations": 500,
        },
        "system": {
            "os": "macos",
            # std::env::consts::ARCH on Apple Silicon is "aarch64", not
            # the "arm64" spelling printed by uname -m.
            "architecture": "aarch64",
            "logicalCpus": 4,
            "releaseBuild": True,
        },
        "runs": runs,
        "gate": {
            "outcome": "not-applicable",
            "filesystem": "apfs",
            "durabilityMeasured": True,
            "runs": len(runs),
            "budgetP95Us": 1000.0,
            "checks": checks,
            "reason": "fixture: APFS is reported only",
        },
    }


class BenchmarkSchemaTests(unittest.TestCase):
    def test_valid_five_run_apfs_report(self):
        validated = apfs.validate_benchmark_report(make_report())
        self.assertEqual(validated["runCount"], 5)
        self.assertEqual(validated["gate"]["outcome"], "not-applicable")
        self.assertEqual(
            [run["ordinaryP99Us"] for run in validated["runs"]],
            [700.0, 701.0, 702.0, 703.0, 704.0],
        )

    def test_producer_architecture_values_are_accepted(self):
        for architecture in ("aarch64", "x86_64"):
            report = make_report()
            report["system"]["architecture"] = architecture
            validated = apfs.validate_benchmark_report(report)
            self.assertEqual(validated["system"]["architecture"], architecture)

    def test_uname_arm64_is_not_the_rust_target_spelling(self):
        report = make_report()
        report["system"]["architecture"] = "arm64"
        with self.assertRaises(apfs.Failure) as caught:
            apfs.validate_benchmark_report(report)
        self.assertTrue(
            any(
                "system.architecture: expected aarch64 or x86_64" in error
                for error in caught.exception.errors
            )
        )

    def test_all_five_runs_are_required(self):
        report = make_report()
        report["runs"].pop()
        with self.assertRaises(apfs.Failure) as caught:
            apfs.validate_benchmark_report(report)
        self.assertTrue(
            any("runs: expected exactly 5" in error for error in caught.exception.errors)
        )

    def test_durability_modes_must_be_apfs_measured(self):
        report = make_report()
        durability = report["runs"][2]["durability"]
        durability["fullfsync"] = False
        durability["checkpointFullfsync"] = False
        durability["durabilityMeasured"] = False
        with self.assertRaises(apfs.Failure) as caught:
            apfs.validate_benchmark_report(report)
        joined = "\n".join(caught.exception.errors)
        self.assertIn("runs[2].durability.fullfsync", joined)
        self.assertIn("runs[2].durability.checkpointFullfsync", joined)
        self.assertIn("runs[2].durability.durabilityMeasured", joined)

    def test_apfs_gate_cannot_become_pass_or_fail(self):
        report = make_report()
        report["gate"]["outcome"] = "pass"
        with self.assertRaises(apfs.Failure) as caught:
            apfs.validate_benchmark_report(report)
        self.assertTrue(
            any("APFS is report-only" in error for error in caught.exception.errors)
        )

    def test_gate_values_must_match_the_five_runs(self):
        report = make_report()
        report["gate"]["checks"][0]["runP95Us"][0] = 1.0
        with self.assertRaises(apfs.Failure) as caught:
            apfs.validate_benchmark_report(report)
        self.assertTrue(
            any("mismatch" in error for error in caught.exception.errors)
        )

    def test_nan_and_infinity_are_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "report.json"
            path.write_text('{"schemaVersion": 1, "value": NaN}', encoding="utf-8")
            with self.assertRaises(apfs.Failure) as caught:
                apfs.read_json(path, "test")
            self.assertIn("malformed JSON", caught.exception.errors[0])

    def test_huge_json_integers_are_not_latencies(self):
        self.assertFalse(apfs.is_number(10**1000))
        self.assertTrue(apfs.is_number(1.5))
        self.assertTrue(apfs.is_number(0))
        self.assertFalse(apfs.is_number(True))

    def test_missing_gated_metric_is_rejected(self):
        report = make_report()
        report["runs"][0]["metrics"] = [
            item
            for item in report["runs"][0]["metrics"]
            if item["name"] != "keyed-append-replay"
        ]
        with self.assertRaises(apfs.Failure) as caught:
            apfs.validate_benchmark_report(report)
        self.assertTrue(
            any("missing keyed-append-replay" in error for error in caught.exception.errors)
        )


class HostileOutputTests(unittest.TestCase):
    def test_candidate_commands_never_reach_summary_or_markdown(self):
        report = make_report()
        hostile = "::add-mask::SECRET\n::set-output name=pwned::true\n$(touch /tmp/x)"
        report["runs"][0]["description"] = hostile
        report["gate"]["reason"] = hostile
        validated = apfs.validate_benchmark_report(report)
        provenance = {
            "candidateSha": CANDIDATE,
            "workflowSha": WORKFLOW,
            "workflowRef": hostile,
            "runId": "1",
            "runAttempt": "1",
            "dataDir": "/tmp/data",
        }
        summary = apfs.render_summary(
            "valid", [], provenance, validated=validated, build_exit=0, benchmark_exit=0
        )
        markdown = apfs.render_markdown(
            "valid",
            [],
            provenance,
            {"device": "/dev/disk3s5", "mountPoint": "/", "fresh": True},
            {"cargoVersion": hostile, "rustcVersion": hostile},
            {"cpuModel": hostile},
            {"benchmark": ["cargo", "run", hostile]},
            validated,
            0,
            0,
        )
        for text in (summary, markdown):
            self.assertNotIn("SECRET", text)
            self.assertNotIn("set-output", text)
            self.assertNotIn("add-mask", text)
            self.assertNotIn("$(touch", text)
        self.assertNotIn("::", summary)
        self.assertIn(CANDIDATE, summary)
        self.assertIn("ordinary p99", summary)

    def test_candidate_environment_has_no_actions_or_cloud_credentials(self):
        with tempfile.TemporaryDirectory() as tmp:
            with mock.patch.dict(
                os.environ,
                {
                    "ACTIONS_RUNTIME_TOKEN": "runtime-secret",
                    "ACTIONS_ID_TOKEN_REQUEST_TOKEN": "oidc-secret",
                    "ACTIONS_ID_TOKEN_REQUEST_URL": "https://example.invalid",
                    "GITHUB_TOKEN": "github-secret",
                    "GITHUB_ENV": "/runner/env",
                    "GITHUB_OUTPUT": "/runner/output",
                    "GITHUB_STEP_SUMMARY": "/runner/summary",
                    "AWS_SECRET_ACCESS_KEY": "aws-secret",
                    "CARGO_HOME": "/runner/cargo",
                    "RUSTUP_HOME": "/runner/rustup",
                    "PATH": "/runner/cargo/bin:/usr/bin:/bin",
                },
                clear=False,
            ):
                env = apfs.minimal_env(tmp)
            self.assertEqual(env["HOME"], str(pathlib.Path(tmp) / "home"))
            self.assertEqual(env["CARGO_HOME"], str(pathlib.Path(tmp) / "cargo-home"))
            self.assertEqual(env["RUSTUP_HOME"], str(pathlib.Path(tmp) / "rustup-home"))
            self.assertEqual(
                env["TOOLCHAIN_BIN"], str(pathlib.Path(tmp) / "toolchain" / "bin")
            )
            self.assertEqual(env["PATH"].split(":")[0], env["TOOLCHAIN_BIN"])
            self.assertNotIn("/runner/cargo/bin", env["PATH"].split(":"))
            self.assertNotIn("GITHUB_ENV", env)
            self.assertNotIn("GITHUB_OUTPUT", env)
            self.assertNotIn("GITHUB_STEP_SUMMARY", env)
            for key, value in env.items():
                self.assertFalse(key.startswith("GITHUB_"), key)
                self.assertFalse(key.startswith("ACTIONS_"), key)
                self.assertNotIn("secret", value)
                self.assertNotIn("TOKEN", key)

    def test_candidate_runs_as_unprivileged_user_with_minimal_env(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = apfs.minimal_env(tmp)
            for key in ("HOME", "CARGO_HOME", "TMPDIR", "CARGO_TARGET_DIR"):
                self.assertEqual(os.stat(env[key]).st_mode & 0o777, 0o777)
            self.assertEqual(env["RUSTUP_AUTO_INSTALL"], "0")
            self.assertEqual(env["RUSTUP_NO_UPDATE_CHECK"], "1")
            with mock.patch.object(
                apfs.shutil,
                "which",
                side_effect=lambda name: f"/usr/bin/{name}",
            ):
                command = apfs.isolated_candidate_command(
                    ["/usr/bin/cargo", "build"], env
                )
            self.assertEqual(
                command[:7],
                [
                    "/usr/bin/sudo",
                    "-n",
                    "-u",
                    "nobody",
                    "--",
                    "/usr/bin/env",
                    "-i",
                ],
            )
            joined = "\n".join(command)
            self.assertIn("USER=nobody", joined)
            self.assertIn("LOGNAME=nobody", joined)
            self.assertNotIn("ACTIONS_RUNTIME_TOKEN", joined)
            self.assertNotIn("GITHUB_TOKEN", joined)

    def test_candidate_directory_symlinks_are_not_followed(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            work = root / "work"
            work.mkdir()
            target = root / "runner-owned"
            target.mkdir()
            target.chmod(0o700)
            (target / "marker").write_text("do not chmod", encoding="utf-8")
            (work / "home").symlink_to(target, target_is_directory=True)
            with self.assertRaises(apfs.Failure):
                apfs.minimal_env(work)
            self.assertEqual(target.stat().st_mode & 0o777, 0o700)

    def test_isolation_does_not_chmod_rustup_home_symlinks(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            rustup = root / "rustup"
            scratch = rustup / "tmp"
            scratch.mkdir(parents=True)
            target = root / "runner-owned"
            target.write_text("do not chmod", encoding="utf-8")
            target.chmod(0o600)
            (scratch / "link").symlink_to(target)
            env = apfs.minimal_env(root / "work")
            env["RUSTUP_HOME"] = str(rustup)
            with mock.patch.object(apfs.sys, "platform", "darwin"), mock.patch.object(
                apfs.shutil,
                "which",
                side_effect=lambda name: f"/usr/bin/{name}",
            ), mock.patch.object(
                apfs.subprocess,
                "run",
                return_value=mock.Mock(returncode=0),
            ):
                apfs.ensure_candidate_isolation(env)
            self.assertEqual(target.stat().st_mode & 0o777, 0o600)
            self.assertTrue((scratch / "link").is_symlink())

    def test_prepare_toolchain_copies_read_only_tree(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            source = root / "source"
            work = root / "work"
            work.mkdir(mode=0o711)
            (source / "bin").mkdir(parents=True)
            (source / "lib").mkdir()
            for name in ("cargo", "rustc"):
                binary = source / "bin" / name
                binary.write_bytes(b"#!/bin/sh\n")
                binary.chmod(0o755)
            library = source / "lib" / "libstd.rlib"
            library.write_bytes(b"stdlib")
            library.chmod(0o664)
            outside = root / "outside"
            outside.write_text("copied, not linked", encoding="utf-8")
            (source / "bin" / "linked").symlink_to(outside)

            info = apfs.prepare_toolchain(work, source_sysroot=source)

            destination = pathlib.Path(info["toolchainDir"])
            self.assertEqual(destination, work / "toolchain")
            self.assertFalse(info["reused"])
            self.assertEqual(
                (destination / "bin" / "cargo").read_bytes(), b"#!/bin/sh\n"
            )
            self.assertTrue((destination / "bin" / "cargo").stat().st_mode & 0o111)
            self.assertFalse((destination / "bin" / "linked").is_symlink())
            self.assertEqual(
                (destination / "bin" / "linked").read_text(encoding="utf-8"),
                "copied, not linked",
            )
            for current, directories, files in os.walk(destination):
                for name in list(directories) + files:
                    mode = os.lstat(pathlib.Path(current) / name).st_mode
                    self.assertEqual(mode & 0o022, 0, pathlib.Path(current) / name)

            reused = apfs.prepare_toolchain(work, source_sysroot=source)
            self.assertTrue(reused["reused"])

    def test_cargo_path_uses_only_the_isolated_toolchain(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            env = apfs.minimal_env(root)
            cargo = root / "toolchain" / "bin" / "cargo"
            cargo.parent.mkdir(parents=True)
            cargo.write_text("#!/bin/sh\n", encoding="utf-8")
            with mock.patch.object(
                apfs.shutil, "which", return_value="/Users/runner/.cargo/bin/cargo"
            ):
                self.assertEqual(apfs.cargo_path(env), str(cargo))
            cargo.unlink()
            with self.assertRaises(apfs.Failure):
                apfs.cargo_path(env)

    def test_prepare_work_dir_rejects_runner_home_and_existing(self):
        tmp_root = (
            pathlib.Path("/private/tmp")
            if pathlib.Path("/private/tmp").is_dir()
            else pathlib.Path("/tmp")
        )
        with tempfile.TemporaryDirectory(dir=tmp_root) as tmp:
            root = pathlib.Path(tmp)
            work = root / "work"
            apfs.prepare_work_dir(work)
            self.assertEqual(work.stat().st_mode & 0o777, 0o711)
            with self.assertRaises(apfs.Failure):
                apfs.prepare_work_dir(work)
            fake_home = root / "runner-home"
            fake_home.mkdir(mode=0o700)
            fake_home.chmod(0o700)
            home_child = fake_home / f".apfs-work-test-{os.getpid()}"
            with mock.patch.object(
                apfs, "_runner_home_roots", return_value=[fake_home]
            ):
                with self.assertRaises(apfs.Failure):
                    apfs.prepare_work_dir(home_child)
            self.assertFalse(home_child.exists())

    def test_work_dir_rejects_symlinked_parent(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            real = root / "real"
            real.mkdir()
            link = root / "link"
            link.symlink_to(real, target_is_directory=True)
            with self.assertRaises(apfs.Failure):
                apfs.prepare_work_dir(link / "work")

    def test_isolation_failure_captures_probe_diagnostics(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = apfs.minimal_env(tmp)
            diagnostics_path = pathlib.Path(tmp) / "isolation.json"
            calls = []

            def fake_run(argv, **kwargs):
                calls.append((argv, kwargs))
                if argv[-1] == "/usr/bin/true":
                    return mock.Mock(returncode=0, stdout=b"", stderr=b"")
                if list(argv[-2:]) == ["cargo", "--version"]:
                    return mock.Mock(
                        returncode=1,
                        stdout=b"",
                        stderr=b"error: could not create temp file: Permission denied",
                    )
                return mock.Mock(returncode=0, stdout=b"uid=65534(nobody)", stderr=b"")

            with mock.patch.object(apfs.sys, "platform", "darwin"), mock.patch.object(
                apfs.shutil,
                "which",
                side_effect=lambda name: f"/usr/bin/{name}",
            ), mock.patch.object(
                apfs.subprocess, "run", side_effect=fake_run
            ):
                with self.assertRaises(apfs.Failure) as caught:
                    apfs.ensure_candidate_isolation(env, diagnostics_path)
            self.assertIn(
                "the candidate user cannot run cargo", caught.exception.errors
            )
            diagnostics = json.loads(diagnostics_path.read_text(encoding="utf-8"))
            self.assertFalse(diagnostics["ok"])
            self.assertIn("cannot run cargo", diagnostics["errors"][0])
            self.assertEqual(
                diagnostics["paths"]["TOOLCHAIN_BIN"]["path"],
                env["TOOLCHAIN_BIN"],
            )
            cargo_probe = next(
                probe
                for probe in diagnostics["probes"]
                if probe["name"] == "candidate-cargo"
            )
            self.assertIn("Permission denied", cargo_probe["stderr"])
            self.assertTrue(calls)
            for _, kwargs in calls:
                self.assertTrue(
                    str(kwargs["cwd"]).startswith(str(pathlib.Path(tmp)))
                )

    def test_isolation_success_records_probe_versions(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = apfs.minimal_env(tmp)
            diagnostics_path = pathlib.Path(tmp) / "isolation.json"
            with mock.patch.object(apfs.sys, "platform", "darwin"), mock.patch.object(
                apfs.shutil,
                "which",
                side_effect=lambda name: f"/usr/bin/{name}",
            ), mock.patch.object(
                apfs.subprocess,
                "run",
                return_value=mock.Mock(
                    returncode=0, stdout=b"cargo 1.100.1", stderr=b""
                ),
            ):
                apfs.ensure_candidate_isolation(env, diagnostics_path)
            diagnostics = json.loads(diagnostics_path.read_text(encoding="utf-8"))
            self.assertTrue(diagnostics["ok"])
            cargo_probe = next(
                probe
                for probe in diagnostics["probes"]
                if probe["name"] == "candidate-cargo"
            )
            self.assertIn("cargo 1.100.1", cargo_probe["stdout"])

    def test_prepare_toolchain_failure_writes_provision_diagnostic(self):
        tmp_root = (
            pathlib.Path("/private/tmp")
            if pathlib.Path("/private/tmp").is_dir()
            else pathlib.Path("/tmp")
        )
        with tempfile.TemporaryDirectory(dir=tmp_root) as tmp:
            root = pathlib.Path(tmp)
            work = root / "work"
            pre = work / "pre"
            controller = root / "controller"
            controller.mkdir()
            args = mock.Mock(
                candidate_sha=CANDIDATE,
                workflow_sha=WORKFLOW,
                repository=REPOSITORY,
                run_id="123",
                run_attempt="1",
                work_dir=str(work),
                pre_dir=str(pre),
                controller_dir=str(controller),
            )
            with mock.patch.object(
                apfs,
                "toolchain_sysroot",
                side_effect=apfs.Failure(
                    "could not locate the installed Rust toolchain"
                ),
            ):
                with self.assertRaises(apfs.Failure):
                    apfs.command_prepare(args)
            provision = json.loads(
                (pre / "toolchain-provision.json").read_text(encoding="utf-8")
            )
            self.assertFalse(provision["ok"])
            self.assertIn(
                "could not locate the installed Rust toolchain",
                provision["errors"],
            )
            self.assertFalse((pre / "isolation.json").exists())

    def test_isolation_unexpected_errors_are_explained(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = apfs.minimal_env(tmp)
            diagnostics_path = pathlib.Path(tmp) / "isolation.json"
            with mock.patch.object(apfs.sys, "platform", "darwin"), mock.patch.object(
                apfs.shutil,
                "which",
                side_effect=lambda name: f"/usr/bin/{name}",
            ), mock.patch.object(
                apfs.subprocess,
                "run",
                return_value=mock.Mock(returncode=0, stdout=b"", stderr=b""),
            ), mock.patch.object(
                apfs,
                "_ensure_candidate_directory",
                side_effect=OSError("read-only filesystem"),
            ):
                with self.assertRaises(OSError):
                    apfs.ensure_candidate_isolation(env, diagnostics_path)
            diagnostics = json.loads(
                diagnostics_path.read_text(encoding="utf-8")
            )
            self.assertFalse(diagnostics["ok"])
            self.assertIn("OSError", diagnostics["errors"][0])
            self.assertIn("read-only filesystem", diagnostics["errors"][0])

    def test_prepare_failure_retains_isolation_and_toolchain_evidence(self):
        tmp_root = (
            pathlib.Path("/private/tmp")
            if pathlib.Path("/private/tmp").is_dir()
            else pathlib.Path("/tmp")
        )
        with tempfile.TemporaryDirectory(dir=tmp_root) as tmp:
            root = pathlib.Path(tmp)
            work = root / "work"
            pre = work / "pre"
            controller = root / "controller"
            controller.mkdir()
            args = mock.Mock(
                candidate_sha=CANDIDATE,
                workflow_sha=WORKFLOW,
                repository=REPOSITORY,
                run_id="123",
                run_attempt="1",
                work_dir=str(work),
                pre_dir=str(pre),
                controller_dir=str(controller),
            )

            def fake_run(argv, **kwargs):
                if argv[-1] == "/usr/bin/true":
                    return mock.Mock(returncode=0, stdout=b"", stderr=b"")
                if list(argv[-2:]) == ["cargo", "--version"]:
                    return mock.Mock(
                        returncode=1,
                        stdout=b"",
                        stderr=b"permission denied",
                    )
                return mock.Mock(returncode=0, stdout=b"", stderr=b"")

            toolchain_info = {
                "toolchainDir": str(work / "toolchain"),
                "cargo": str(work / "toolchain" / "bin" / "cargo"),
                "rustc": str(work / "toolchain" / "bin" / "rustc"),
                "reused": False,
            }
            with mock.patch.object(
                apfs, "prepare_toolchain", return_value=toolchain_info
            ), mock.patch.object(apfs.sys, "platform", "darwin"), mock.patch.object(
                apfs.shutil,
                "which",
                side_effect=lambda name: f"/usr/bin/{name}",
            ), mock.patch.object(
                apfs.subprocess, "run", side_effect=fake_run
            ):
                with self.assertRaises(apfs.Failure):
                    apfs.command_prepare(args)
            self.assertTrue((pre / "toolchain-provision.json").is_file())
            self.assertTrue((pre / "isolation.json").is_file())
            diagnostics = json.loads(
                (pre / "isolation.json").read_text(encoding="utf-8")
            )
            self.assertFalse(diagnostics["ok"])
            self.assertIn(
                "the candidate user cannot run cargo", diagnostics["errors"]
            )

    def test_isolation_path_probe_failure_blocks_before_build(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = apfs.minimal_env(tmp)
            diagnostics_path = pathlib.Path(tmp) / "isolation.json"

            def fake_run(argv, **kwargs):
                if "/usr/bin/stat" in argv:
                    return mock.Mock(
                        returncode=1,
                        stdout=b"",
                        stderr=b"stat: Permission denied",
                    )
                return mock.Mock(returncode=0, stdout=b"", stderr=b"")

            with mock.patch.object(apfs.sys, "platform", "darwin"), mock.patch.object(
                apfs.shutil,
                "which",
                side_effect=lambda name: f"/usr/bin/{name}",
            ), mock.patch.object(
                apfs.subprocess, "run", side_effect=fake_run
            ):
                with self.assertRaises(apfs.Failure) as caught:
                    apfs.ensure_candidate_isolation(env, diagnostics_path)
            self.assertIn(
                "the candidate user cannot access the benchmark paths",
                caught.exception.errors,
            )
            diagnostics = json.loads(diagnostics_path.read_text(encoding="utf-8"))
            self.assertFalse(diagnostics["ok"])

    def test_isolated_cleanup_uses_empty_env_and_safe_cwd(self):
        with mock.patch.object(
            apfs.shutil, "which", return_value="/usr/bin/sudo"
        ), mock.patch.object(
            apfs.subprocess, "run", return_value=mock.Mock(returncode=0)
        ) as run:
            apfs._kill_process_group(mock.Mock(pid=12345), isolated=True)
        kwargs = run.call_args.kwargs
        self.assertEqual(kwargs["env"], {})
        self.assertEqual(kwargs["cwd"], "/")

    def test_malicious_exit_file_is_rejected_without_echo(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "build.exit"
            path.write_text("$(curl https://example.invalid)\n", encoding="utf-8")
            with self.assertRaises(apfs.Failure) as caught:
                apfs.parse_exit(path, "build exit")
            self.assertEqual(caught.exception.errors, ["build exit: invalid exit status"])

    def test_staging_copies_regular_bytes_and_refuses_symlinks(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            source = root / "source"
            destination = root / "destination"
            source.mkdir()
            destination.mkdir()
            (destination / "candidate-extra").write_text("remove me", encoding="utf-8")
            payload = b"\xff\x00::add-mask::not-a-command\n"
            (source / "log").write_bytes(payload)
            (source / "link").symlink_to("/etc/passwd")
            apfs.stage_files(source, destination, ("log", "link", "missing"))
            self.assertEqual((destination / "log").read_bytes(), payload)
            self.assertFalse((destination / "link").exists())
            self.assertFalse((destination / "missing").exists())
            self.assertFalse((destination / "candidate-extra").exists())


class ApfsVerificationTests(unittest.TestCase):
    def _evidence(self, tmp, personality="APFS", filesystem_type="apfs", device="/dev/disk3s5"):
        root = pathlib.Path(tmp)
        data = root / "data"
        data.mkdir()
        mount = str(root)
        df = (
            "Filesystem 512-blocks Used Available Capacity Mounted on\n"
            f"{device} 1000 1 999 1% {mount}\n"
        ).encode()
        info = plistlib.dumps(
            {
                "FilesystemPersonality": personality,
                "FilesystemType": filesystem_type,
                "MountPoint": mount,
                "VolumeName": "Data",
            }
        )

        def fake_run(argv, timeout=30):
            if argv[0] == "/bin/df":
                return 0, df, b""
            if argv[0] == "/usr/sbin/diskutil":
                return 0, info, b""
            return 127, b"", b"unexpected"

        with mock.patch.object(apfs, "_run_system_command", side_effect=fake_run):
            return apfs.verify_apfs(data, require_empty=True)

    def test_genuine_apfs_is_verified_via_df_and_diskutil(self):
        with tempfile.TemporaryDirectory() as tmp:
            evidence = self._evidence(tmp)
        self.assertTrue(evidence["verified"], evidence)
        self.assertTrue(evidence["apfs"])
        self.assertTrue(evidence["fresh"])
        self.assertEqual(evidence["device"], "/dev/disk3s5")

    def test_hfs_fails_closed(self):
        with tempfile.TemporaryDirectory() as tmp:
            evidence = self._evidence(tmp, personality="HFS+", filesystem_type="hfs")
        self.assertFalse(evidence["verified"])
        self.assertFalse(evidence["apfs"])
        self.assertTrue(any("APFS" in error for error in evidence["errors"]))

    def test_non_device_df_source_fails_closed(self):
        with tempfile.TemporaryDirectory() as tmp:
            evidence = self._evidence(tmp, device="map auto_home")
        self.assertFalse(evidence["verified"])
        self.assertTrue(any("local device" in error for error in evidence["errors"]))

    def test_symlink_data_directory_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            real = root / "real"
            real.mkdir()
            link = root / "link"
            link.symlink_to(real, target_is_directory=True)
            evidence = apfs.verify_apfs(link, require_empty=True)
        self.assertFalse(evidence["verified"])
        self.assertIn("symlink", evidence["errors"][0])

    def test_apfs_verification_allows_firmlink_realpath(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            data = root / "data"
            data.mkdir()
            resolved_mount = root / "resolved-mount"
            resolved_data = resolved_mount / "private" / "tmp" / "data"
            resolved_data.mkdir(parents=True)
            df = (
                "Filesystem 512-blocks Used Available Capacity Mounted on\n"
                "/dev/disk3s5 1000 1 999 1% /System/Volumes/Data\n"
            ).encode()
            info = plistlib.dumps(
                {
                    "FilesystemPersonality": "APFS",
                    "FilesystemType": "apfs",
                    "MountPoint": "/System/Volumes/Data",
                    "VolumeName": "Data",
                }
            )
            real_realpath = os.path.realpath

            def fake_realpath(path):
                text = str(path)
                if text == str(data):
                    return str(resolved_data)
                if text == "/System/Volumes/Data":
                    return str(resolved_mount)
                return real_realpath(path)

            def fake_run(argv, timeout=30):
                if argv[0] == "/bin/df":
                    return 0, df, b""
                if argv[0] == "/usr/sbin/diskutil":
                    return 0, info, b""
                return 127, b"", b"unexpected"

            with mock.patch.object(
                apfs.os.path, "realpath", side_effect=fake_realpath
            ), mock.patch.object(
                apfs, "_run_system_command", side_effect=fake_run
            ):
                evidence = apfs.verify_apfs(data, require_empty=True)
            self.assertTrue(evidence["verified"], evidence)
            self.assertEqual(
                evidence["resolvedDataDir"], str(resolved_data)
            )

    def test_apfs_verification_allows_same_device_firmlink_mount(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            data = root / "data"
            data.mkdir()
            mount_dir = root / "mount"
            mount_dir.mkdir()
            df = (
                "Filesystem 512-blocks Used Available Capacity Mounted on\n"
                "/dev/disk3s5 1000 1 999 1% /System/Volumes/Data\n"
            ).encode()
            info = plistlib.dumps(
                {
                    "FilesystemPersonality": "APFS",
                    "FilesystemType": "apfs",
                    "MountPoint": "/System/Volumes/Data",
                    "VolumeName": "Data",
                }
            )
            real_realpath = os.path.realpath

            def fake_realpath(path):
                if str(path) == "/System/Volumes/Data":
                    return str(mount_dir)
                return real_realpath(path)

            def fake_run(argv, timeout=30):
                if argv[0] == "/bin/df":
                    return 0, df, b""
                if argv[0] == "/usr/sbin/diskutil":
                    return 0, info, b""
                return 127, b"", b"unexpected"

            with mock.patch.object(
                apfs.os.path, "realpath", side_effect=fake_realpath
            ), mock.patch.object(
                apfs, "_run_system_command", side_effect=fake_run
            ):
                evidence = apfs.verify_apfs(data, require_empty=True)
            self.assertTrue(evidence["verified"], evidence)
            self.assertEqual(
                evidence["statDevice"], evidence["mountStatDevice"]
            )

    def test_apfs_verification_allows_firmlink_df_mount_alias(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            data = root / "data"
            data.mkdir()
            mount_dir = root / "mount"
            mount_dir.mkdir()
            df_mount_dir = root / "df-mount"
            df_mount_dir.mkdir()
            df = (
                "Filesystem 512-blocks Used Available Capacity Mounted on\n"
                "/dev/disk3s5 1000 1 999 1% /private/tmp\n"
            ).encode()
            info = plistlib.dumps(
                {
                    "FilesystemPersonality": "APFS",
                    "FilesystemType": "apfs",
                    "MountPoint": "/System/Volumes/Data",
                    "VolumeName": "Data",
                }
            )
            real_realpath = os.path.realpath

            def fake_realpath(path):
                text = str(path)
                if text == "/System/Volumes/Data":
                    return str(mount_dir)
                if text == "/private/tmp":
                    return str(df_mount_dir)
                return real_realpath(path)

            def fake_run(argv, timeout=30):
                if argv[0] == "/bin/df":
                    return 0, df, b""
                if argv[0] == "/usr/sbin/diskutil":
                    return 0, info, b""
                return 127, b"", b"unexpected"

            with mock.patch.object(
                apfs.os.path, "realpath", side_effect=fake_realpath
            ), mock.patch.object(
                apfs, "_run_system_command", side_effect=fake_run
            ):
                evidence = apfs.verify_apfs(data, require_empty=True)
            self.assertTrue(evidence["verified"], evidence)
            self.assertEqual(
                evidence["statDevice"], evidence["mountStatDevice"]
            )

    def test_benchmark_evidence_must_still_be_fresh(self):
        evidence = {
            "verified": True,
            "apfs": True,
            "fresh": False,
            "device": "/dev/disk3s5",
            "diskutilMountPoint": "/System/Volumes/Data",
            "filesystemPersonality": "APFS",
            "filesystemType": "apfs",
        }
        with self.assertRaises(apfs.Failure) as caught:
            apfs.validate_filesystem_evidence(
                evidence, "benchmark filesystem", require_fresh=True
            )
        self.assertIn("fresh", caught.exception.errors[0])


class WorkflowPolicyTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        root = pathlib.Path(__file__).resolve().parent.parent
        cls.workflow = (root / ".github/workflows/apfs-benchmark.yml").read_text(
            encoding="utf-8"
        )

    def test_manual_only_clean_hosted_macos(self):
        self.assertIn("workflow_dispatch:", self.workflow)
        self.assertIn("runs-on: macos-latest", self.workflow)
        for line in self.workflow.splitlines():
            self.assertIsNone(
                __import__("re").match(r"^\s+(push|pull_request|schedule):", line),
                line,
            )
        self.assertNotIn("pull_request_target:", self.workflow)

    def test_least_permissions_and_no_secret_inputs(self):
        self.assertIn("permissions:\n  contents: read", self.workflow)
        self.assertNotIn("id-token:", self.workflow)
        self.assertNotIn("actions: write", self.workflow)
        self.assertNotIn("pull-requests:", self.workflow)
        self.assertNotIn("secrets.", self.workflow)
        self.assertGreaterEqual(self.workflow.count("persist-credentials: false"), 2)

    def test_no_cache_and_no_actions_command_sinks(self):
        self.assertNotIn("actions/cache", self.workflow)
        self.assertNotIn("rust-cache", self.workflow)
        self.assertNotIn("GITHUB_ENV", self.workflow)
        self.assertNotIn("GITHUB_OUTPUT", self.workflow)
        self.assertNotIn("${{ secrets.", self.workflow)
        for line in self.workflow.splitlines():
            if "${{ inputs." in line:
                self.assertRegex(
                    line.strip(),
                    r"^[A-Z_]+: \$\{\{ inputs\.[a-z_]+ \}\}$",
                )

    def test_candidate_work_root_is_world_traversable_not_runner_home(self):
        self.assertIn(
            "APFS_WORK_DIR: /private/tmp/apfs-benchmark-"
            "${{ github.run_id }}-${{ github.run_attempt }}",
            self.workflow,
        )
        self.assertNotIn("runner.temp", self.workflow)
        self.assertIn("/pre/isolation.json", self.workflow)
        self.assertIn("/pre/toolchain-provision.json", self.workflow)
        self.assertIn("/build/isolation.json", self.workflow)
        self.assertIn("/raw/isolation.json", self.workflow)

    def test_all_actions_are_sha_pinned_and_candidate_is_an_input(self):
        self.assertIn("candidate_sha:", self.workflow)
        self.assertIn("^[0-9a-f]{40}$", self.workflow)
        for line in self.workflow.splitlines():
            if "uses:" in line:
                self.assertRegex(
                    line.strip(),
                    r"^uses: [A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+@[0-9a-f]{40}( # .+)?$",
                )

    def test_report_job_uses_fresh_controller_and_raw_artifacts_are_untrusted(self):
        self.assertIn("needs: benchmark", self.workflow)
        self.assertIn("if: always()", self.workflow)
        self.assertIn('scripts/apfs_benchmark.py" report', self.workflow)
        self.assertIn("untrusted", self.workflow.lower())
        self.assertIn("GITHUB_STEP_SUMMARY", self.workflow)
        report_job = self.workflow.split("\n  report:\n", 1)[1]
        self.assertNotIn("execute-build", report_job)
        self.assertNotIn("execute-benchmark", report_job)
        self.assertNotIn('scripts/apfs_benchmark.py" prepare', report_job)

    def test_candidate_fetch_has_no_credentials_or_token_env(self):
        helper = (
            pathlib.Path(__file__).resolve().parent / "apfs_benchmark.py"
        ).read_text(encoding="utf-8")
        self.assertIn('"GIT_CONFIG_GLOBAL": "/dev/null"', helper)
        self.assertIn('"GIT_CONFIG_SYSTEM": "/dev/null"', helper)
        self.assertIn("https://github.com/{repository}.git", helper)
        self.assertNotIn("GITHUB_TOKEN", helper)
        self.assertNotIn("ACTIONS_RUNTIME_TOKEN", helper)
        self.assertIn('"--locked"', helper)


class CommandTests(unittest.TestCase):
    def test_candidate_supported_locked_command(self):
        command = apfs.benchmark_command("/opt/cargo/bin/cargo", "/verified/data")
        self.assertEqual(command[:3], ["/opt/cargo/bin/cargo", "run", "--locked"])
        for flag in (
            "--release",
            "-p",
            "kindling-bench",
            "--profile",
            "standard",
            "--only-group",
            "keyed-durable",
            "--runs",
            "5",
            "--data-dir",
            "/verified/data",
            "--pretty",
        ):
            self.assertIn(flag, command)
        self.assertEqual(command[command.index("--runs") + 1], "5")
        self.assertIn("--locked", apfs.build_command("/opt/cargo/bin/cargo"))


class EndToEndReportTests(unittest.TestCase):
    def test_report_binds_provenance_and_writes_safe_outputs(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            pre = root / "pre"
            build = root / "build"
            raw = root / "raw"
            out = root / "out"
            data_dir = root / "data"
            data_dir.mkdir()
            for directory in (pre, build, raw):
                directory.mkdir()
            command = apfs.benchmark_command("/opt/cargo/bin/cargo", str(data_dir))
            apfs.write_json(
                pre / "provenance.json",
                {
                    "schemaVersion": 1,
                    "candidate": {
                        "sha": CANDIDATE,
                        "head": CANDIDATE,
                        "repository": REPOSITORY,
                    },
                    "workflow": {
                        "sha": WORKFLOW,
                        "ref": "eddacraft/kindling/.github/workflows/apfs-benchmark.yml@refs/heads/main",
                        "repository": REPOSITORY,
                        "runId": "123",
                        "runAttempt": "1",
                    },
                    "controller": {"head": WORKFLOW},
                    "dataDir": str(data_dir),
                    "createdAtEpochMs": 1765372800000,
                },
            )
            apfs.write_json(
                pre / "filesystem.json",
                {
                    "verified": True,
                    "apfs": True,
                    "fresh": True,
                    "dataDir": str(data_dir),
                    "device": "/dev/disk3s5",
                    "diskutilMountPoint": str(root),
                    "filesystemPersonality": "APFS",
                    "filesystemType": "apfs",
                    "volumeName": "Data",
                },
            )
            apfs.write_json(pre / "host.json", {"macosProductVersion": "27.0"})
            apfs.write_json(
                pre / "toolchain.json",
                {"cargoVersion": "cargo 1.100.1", "rustcVersion": "rustc 1.100.1"},
            )
            apfs.write_json(
                pre / "command.json",
                {"build": apfs.build_command("/opt/cargo/bin/cargo"),
                 "benchmark": command,
                 "dataDir": str(data_dir)},
            )
            apfs.write_text(pre / "candidate-head.txt", CANDIDATE + "\n")
            apfs.write_text(pre / "candidate-status.txt", "")
            apfs.write_text(build / "build.exit", "0\n")
            apfs.write_text(build / "build.stdout.log", "")
            apfs.write_text(build / "build.stderr.log", "")
            apfs.write_text(build / "candidate-head.txt", CANDIDATE + "\n")
            apfs.write_text(build / "candidate-status.txt", "")
            apfs.write_text(raw / "benchmark.exit", "0\n")
            apfs.write_json(raw / "benchmark.stdout.json", make_report())
            apfs.write_text(raw / "benchmark.stderr.log", "")
            apfs.write_json(
                raw / "benchmark.filesystem.json",
                {
                    "verified": True,
                    "apfs": True,
                    "fresh": True,
                    "dataDir": str(data_dir),
                    "device": "/dev/disk3s5",
                    "diskutilMountPoint": str(root),
                    "filesystemPersonality": "APFS",
                    "filesystemType": "apfs",
                },
            )
            apfs.write_json(
                raw / "benchmark.command.json",
                {"benchmark": command, "dataDir": str(data_dir)},
            )
            args = [
                "report",
                "--candidate-sha",
                CANDIDATE,
                "--workflow-sha",
                WORKFLOW,
                "--repository",
                REPOSITORY,
                "--run-id",
                "123",
                "--run-attempt",
                "1",
                "--pre-dir",
                str(pre),
                "--build-dir",
                str(build),
                "--raw-dir",
                str(raw),
                "--out-dir",
                str(out),
            ]
            self.assertEqual(apfs.main(args), 0)
            report = json.loads((out / "report.json").read_text(encoding="utf-8"))
            summary = (out / "summary.md").read_text(encoding="utf-8")
            self.assertEqual(report["status"], "valid")
            self.assertEqual(report["buildExit"], 0)
            self.assertEqual(report["benchmarkExit"], 0)
            self.assertEqual(len(report["validated"]["runs"]), 5)
            self.assertEqual(report["interpretation"]["powerLossProof"], False)
            self.assertIn("700.000", summary)
            self.assertNotIn("::", summary)


if __name__ == "__main__":
    unittest.main()