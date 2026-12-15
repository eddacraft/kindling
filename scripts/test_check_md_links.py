#!/usr/bin/env python3
"""Tests for check-md-links.py.

Each test builds a small git repository of fixture Markdown files in a
temporary directory, stages them, and runs the checker against it with --root.

Run with: python3 -m unittest discover -s scripts -p 'test_*.py'
"""
import os
import pathlib
import subprocess
import sys
import tempfile
import unittest

SCRIPT = pathlib.Path(__file__).resolve().parent / "check-md-links.py"


class CheckMdLinks(unittest.TestCase):
    def run_checker(self, files, untracked=None, symlinks=None):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            subprocess.run(["git", "init", "-q"], cwd=root, check=True)
            for name, text in files.items():
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(text, encoding="utf-8")
            for name, target in (symlinks or {}).items():
                (root / name).parent.mkdir(parents=True, exist_ok=True)
                os.symlink(target, root / name)
            subprocess.run(["git", "add", "-A"], cwd=root, check=True)
            for name, text in (untracked or {}).items():
                (root / name).write_text(text, encoding="utf-8")
            return subprocess.run(
                [sys.executable, str(SCRIPT), "--root", str(root)],
                capture_output=True,
                text=True,
                check=False,
            )

    def assert_ok(self, result, checked):
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(f"Markdown links OK: {checked} relative link(s) checked", result.stdout)

    def assert_rejected(self, result, *needles):
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        for needle in needles:
            self.assertIn(needle, result.stderr)

    def test_valid_links_pass(self):
        files = {
            "README.md": "\n".join(
                [
                    "# Title",
                    "",
                    "## Getting started",
                    "",
                    "See [the guide](docs/guide.md), [docs](docs/), [docs again](./docs),",
                    "[a heading](docs/guide.md#the-v1-api-uds--tcp), [self](#getting-started),",
                    "![logo](docs/logo%20file.md) and [spaced](<docs/logo file.md>).",
                    "[Root-relative](/docs/guide.md#install) and [ref][guide].",
                    "",
                    "[guide]: docs/guide.md#install",
                ]
            ),
            "docs/guide.md": "# Guide\n\n## Install\n\n## The `v1` API (UDS / TCP)\n",
            "docs/logo file.md": "logo\n",
        }
        self.assert_ok(self.run_checker(files), 9)

    def test_external_links_are_skipped(self):
        files = {
            "README.md": "[a](https://example.com/x.md) [b](http://e.com) "
            "[c](mailto:a@b.c) [d](//cdn.example.com/x) [e](vscode:extension/x)\n"
        }
        self.assert_ok(self.run_checker(files), 0)

    def test_missing_file_fails(self):
        result = self.run_checker({"docs/a.md": "Intro.\n\nSee [b](./b.md).\n"})
        self.assert_rejected(
            result,
            "docs/a.md:3: missing link target: ./b.md",
            "1 broken link(s) out of 1 relative link(s) checked",
        )

    def test_missing_anchor_fails(self):
        files = {
            "a.md": "[b](b.md#nowhere) and [self](#also-nowhere)\n\n# A\n",
            "b.md": "# B\n",
        }
        self.assert_rejected(
            self.run_checker(files),
            "a.md:1: missing anchor #nowhere in b.md",
            "a.md:1: missing anchor #also-nowhere in a.md",
        )

    def test_untracked_target_counts_as_missing(self):
        result = self.run_checker({"a.md": "[b](b.md)\n"}, untracked={"b.md": "# B\n"})
        self.assert_rejected(result, "a.md:1: missing link target: b.md")

    def test_link_leaving_the_repository_fails(self):
        result = self.run_checker({"a.md": "[up](../outside.md)\n"})
        self.assert_rejected(result, "a.md:1: link leaves the repository: ../outside.md")

    def test_code_is_ignored(self):
        files = {
            "a.md": "\n".join(
                [
                    "Use `[x](missing.md)` inline.",
                    "```md",
                    "[y](missing.md)",
                    "```",
                    "~~~~",
                    "[z](missing.md#a)",
                    "```",
                    "~~~~",
                    "- A list item:",
                    "",
                    "      ```sh",
                    "      [w](missing.md)",
                    "      ```",
                    "<!-- [v](missing.md) --> Prose. <!--",
                    "[u](missing.md)",
                    "-->",
                ]
            )
        }
        self.assert_ok(self.run_checker(files), 0)

    def test_front_matter_is_ignored(self):
        files = {"a.md": "---\nsee: [x](missing.md)\n---\n# A\n"}
        self.assert_ok(self.run_checker(files), 0)

    def test_exclusions(self):
        files = {
            "packages/x/vendor/up/docs/index.md": "[gone](./gone.html)\n",
            "plans/modules/.module.template.md": "[gone](../execution/MOD.actions.md)\n",
            "plans/execution/.actions.template.md": "[gone](../modules/module.aps.md)\n",
            "plans/modules/01-real.aps.md": "[gone](./gone.aps.md)\n",
            "plans/modules/template.md": "[gone](./also-gone.md)\n",
        }
        result = self.run_checker(files)
        self.assert_rejected(
            result,
            "plans/modules/01-real.aps.md:1: missing link target: ./gone.aps.md",
            "plans/modules/template.md:1: missing link target: ./also-gone.md",
            "2 broken link(s) out of 2 relative link(s) checked",
        )

    def test_vendor_targets_can_still_be_linked(self):
        files = {
            "a.md": "[upstream](vendor/up/README.md#usage)\n",
            "vendor/up/README.md": "# Up\n\n## Usage\n",
        }
        self.assert_ok(self.run_checker(files), 1)

    def test_heading_slugs(self):
        files = {
            "b.md": "\n".join(
                [
                    "---",
                    "title: Front matter is not a heading",
                    "---",
                    "# Repeat",
                    "# Repeat",
                    "## Repeat ##",
                    "## **Bold** and [link](x.md): done!",
                    "## Évidence & Ünïcode",
                    "Setext heading",
                    "--------------",
                    "<a id=\"custom-id\"></a>",
                    "## `try_emit_command_invoked`",
                    "## `project_root` / `repo_id`",
                    "## snake_case_name and __init__ and _em_",
                    "## `append_observation()` and `close_capsule()`",
                    "## Foo &amp; Bar `&amp;`",
                    "> ## Quoted heading",
                    "## \\_escaped\\_ <!-- a note -->",
                    "<!--",
                    "# Commented-out heading",
                    "-->",
                    "```",
                    "# not a heading",
                    "```",
                ]
            ),
            "x.md": "x\n",
            "a.md": " ".join(
                f"[{i}](b.md#{a})"
                for i, a in enumerate(
                    [
                        "repeat",
                        "repeat-1",
                        "repeat-2",
                        "bold-and-link-done",
                        "évidence--ünïcode",
                        "setext-heading",
                        "custom-id",
                        "try_emit_command_invoked",
                        "project_root--repo_id",
                        "snake_case_name-and-init-and-em",
                        "append_observation-and-close_capsule",
                        "foo--bar-amp",
                        "quoted-heading",
                        "_escaped_",
                        "Repeat",
                    ]
                )
            )
            + "\n",
        }
        self.assert_ok(self.run_checker(files), 16)
        files["a.md"] = (
            "[x](b.md#not-a-heading) [y](b.md#title-front-matter-is-not-a-heading) "
            "[z](b.md#tryemitcommand_invoked) [w](b.md#commented-out-heading)\n"
        )
        self.assert_rejected(
            self.run_checker(files),
            "missing anchor #not-a-heading in b.md",
            "missing anchor #title-front-matter-is-not-a-heading in b.md",
            "missing anchor #tryemitcommand_invoked in b.md",
            "missing anchor #commented-out-heading in b.md",
        )

    def test_anchors_on_non_markdown_targets_are_not_checked(self):
        files = {"a.md": "[code](src/main.rs#L10)\n", "src/main.rs": "fn main() {}\n"}
        self.assert_ok(self.run_checker(files), 1)

    @unittest.skipIf(os.name == "nt", "symlinks need privileges on Windows")
    def test_tracked_symlinks_are_targets_not_sources(self):
        result = self.run_checker(
            {"a.md": "[linked](linked.md)\n"},
            symlinks={"linked.md": "/nonexistent/outside/the/repo.md"},
        )
        self.assert_ok(result, 1)


if __name__ == "__main__":
    unittest.main()
