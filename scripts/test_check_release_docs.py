#!/usr/bin/env python3
"""Tests for check-release-docs.py.

The checker reads the two records from its own repository root, so each test
copies it into a temporary tree next to fixture records and runs it there.

Run with: python3 -m unittest discover -s scripts -p 'test_*.py'
"""
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest

SCRIPT = pathlib.Path(__file__).resolve().parent / "check-release-docs.py"


def record(title, other, headings):
    lines = [f"# {title}", "", f"See [the other record](./{other}).", ""]
    for heading in headings:
        lines += [heading, "", "- An entry.", ""]
    return "\n".join(lines)


VALID = ["## [Unreleased]", "## [0.2.0] - 2026-02-28", "## [0.1.0] - 2026-01-02"]
MISALIGNED = (
    "ERROR: Release versions/dates or ordering differ between changelog and engineering history"
)


class CheckReleaseDocs(unittest.TestCase):
    def run_checker(self, changelog, history):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "scripts").mkdir()
            shutil.copy(SCRIPT, root / "scripts" / SCRIPT.name)
            (root / "CHANGELOG.md").write_text(
                record("Changelog", "ENGINEERING-HISTORY.md", changelog), encoding="utf-8"
            )
            (root / "ENGINEERING-HISTORY.md").write_text(
                record("Engineering history", "CHANGELOG.md", history), encoding="utf-8"
            )
            return subprocess.run(
                [sys.executable, str(root / "scripts" / SCRIPT.name)],
                capture_output=True,
                text=True,
                check=False,
            )

    def assert_rejected(self, result, *needles):
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        for needle in needles:
            self.assertIn(needle, result.stderr)

    def test_valid_records_pass(self):
        result = self.run_checker(VALID, VALID)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Release docs OK: 2 historical versions", result.stdout)

    def test_same_malformed_date_in_both_records_is_rejected(self):
        headings = VALID[:1] + ["## [0.2.0] - 2026/02/28"] + VALID[2:]
        result = self.run_checker(headings, headings)
        self.assert_rejected(
            result,
            "CHANGELOG.md: malformed version heading '## [0.2.0] - 2026/02/28'",
            "ENGINEERING-HISTORY.md: malformed version heading '## [0.2.0] - 2026/02/28'",
        )

    def test_heading_without_the_date_separator_is_rejected(self):
        headings = VALID[:1] + ["## [0.2.0] 2026-02-28"] + VALID[2:]
        result = self.run_checker(headings, headings)
        self.assert_rejected(
            result,
            "CHANGELOG.md: malformed version heading '## [0.2.0] 2026-02-28'",
            "ENGINEERING-HISTORY.md: malformed version heading '## [0.2.0] 2026-02-28'",
        )

    def test_impossible_calendar_date_is_rejected(self):
        headings = VALID[:1] + ["## [0.2.0] - 2026-02-30"] + VALID[2:]
        result = self.run_checker(headings, headings)
        self.assert_rejected(
            result,
            "CHANGELOG.md: 0.2.0 has an impossible release date 2026-02-30",
            "ENGINEERING-HISTORY.md: 0.2.0 has an impossible release date 2026-02-30",
        )

    def test_malformed_heading_is_reported_against_its_own_file(self):
        broken = VALID[:1] + ["## [0.2.0] - 26-02-28"] + VALID[2:]
        result = self.run_checker(VALID, broken)
        self.assert_rejected(
            result, "ENGINEERING-HISTORY.md: malformed version heading '## [0.2.0] - 26-02-28'"
        )
        self.assertNotIn("CHANGELOG.md: malformed", result.stderr)

    def assert_only_misaligned(self, result):
        # Each record is valid on its own, so the alignment check must be the
        # only reason the checker rejects them.
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(result.stderr.splitlines(), [MISALIGNED])

    def test_valid_records_with_different_releases_are_rejected(self):
        history = VALID[:1] + ["## [0.3.0] - 2026-02-28"] + VALID[2:]
        self.assert_only_misaligned(self.run_checker(VALID, history))

    def test_valid_records_missing_a_release_in_one_are_rejected(self):
        self.assert_only_misaligned(self.run_checker(VALID, VALID[:2]))

    def test_same_release_with_different_dates_is_rejected(self):
        history = VALID[:1] + ["## [0.2.0] - 2026-03-01"] + VALID[2:]
        self.assert_only_misaligned(self.run_checker(VALID, history))

    def test_same_releases_in_a_different_order_are_rejected(self):
        history = [VALID[0], VALID[2], VALID[1]]
        self.assert_only_misaligned(self.run_checker(VALID, history))


if __name__ == "__main__":
    unittest.main()
