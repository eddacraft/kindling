#!/usr/bin/env python3
"""Check relative links and anchors in the repository's tracked Markdown files.

Offline and dependency-free. For every tracked `*.md` file (from `git ls-files`)
it checks that each relative link target is a tracked file or directory, and
that each `#anchor` names a heading (GitHub-style slug) or an explicit
`<a id>`/`<a name>` in the target Markdown file. External links (http, https,
mailto and any other URL scheme) are skipped, as are fenced code blocks, inline
code spans, HTML comments and YAML front matter.

Excluded from checking, as files that are linked from:
  - anything under a `vendor/` directory (upstream copies, kept as shipped);
  - APS templates, `plans/**/.*.template.md` (placeholder targets by design).

Run from anywhere: python3 scripts/check-md-links.py [--root DIR]
"""
import argparse
import collections
import html
import pathlib
import posixpath
import re
import subprocess
import sys
import unicodedata
import urllib.parse

ROOT = pathlib.Path(__file__).resolve().parent.parent

# Fences inside list items can be indented further than CommonMark's 0-3 spaces.
FENCE = re.compile(r"^[ \t]*(`{3,}|~{3,})")
ATX = re.compile(r"^ {0,3}(#{1,6})(?:[ \t]+(.*?))?(?:[ \t]+#+)?[ \t]*$")
SETEXT = re.compile(r"^ {0,3}(=+|-+)[ \t]*$")
CODE_SPAN = re.compile(r"(`+)(.+?)\1", re.S)
BLOCKQUOTE = re.compile(r"^ {0,3}(?:>[ \t]?)+")
# `_` emphasis only opens and closes outside a word, so snake_case survives.
UNDERSCORE_EMPHASIS = re.compile(r"(?<!\w)(_{1,3})(?=[^\s_])(.+?)(?<=[^\s_])\1(?!\w)")
HTML_ANCHOR = re.compile(r"<a\s[^>]*?\b(?:id|name)\s*=\s*[\"']([^\"']+)[\"']", re.I)
# Inline link or image: [text](target "title"). The text may hold one level of
# nested brackets, as in [![badge](img)](target).
INLINE = re.compile(
    r"!?\[(?:[^\[\]]|\[[^\[\]]*\])*\]\(\s*(<[^>\n]*>|[^\s()]*(?:\([^\s()]*\)[^\s()]*)*)"
    r"(?:\s+(?:\"[^\"]*\"|'[^']*'|\([^)]*\)))?\s*\)"
)
REFERENCE_DEF = re.compile(r"^ {0,3}\[[^\]]+\]:\s*(<[^>\n]*>|\S+)")
SCHEME = re.compile(r"^[A-Za-z][A-Za-z0-9+.-]*:")


def excluded(path):
    parts = path.split("/")
    if "vendor" in parts[:-1]:
        return True
    name = parts[-1]
    return parts[0] == "plans" and name.startswith(".") and name.endswith(".template.md")


def blank_comments(line, open_comment):
    """Blank HTML comment text in one line; return (line, still in a comment)."""
    out = []
    pos = 0
    while pos < len(line):
        if open_comment:
            close = line.find("-->", pos)
            end = len(line) if close < 0 else close + 3
            out.append(" " * (end - pos))
            pos = end
            open_comment = close < 0
        else:
            start = line.find("<!--", pos)
            end = len(line) if start < 0 else start
            out.append(line[pos:end])
            pos = end
            if start >= 0:
                out.append("    ")
                pos += 4
                open_comment = True
    return "".join(out), open_comment


def prose_lines(text):
    """Yield (line number, line) for every line, blanking non-prose content.

    YAML front matter, fenced code blocks and HTML comments come back as empty
    lines, so line numbers hold and a blank still separates paragraphs.
    """
    lines = text.splitlines()
    front_end = 0
    if lines and lines[0].strip() == "---":
        end = next((i for i, l in enumerate(lines[1:], 1) if l.strip() in ("---", "...")), None)
        front_end = end + 1 if end else 0
    fence = None
    comment = False
    for index, line in enumerate(lines):
        number = index + 1
        if index < front_end:
            yield number, ""
            continue
        m = FENCE.match(line)
        if fence:
            if m and m.group(1)[0] == fence[0] and len(m.group(1)) >= len(fence):
                fence = None
            yield number, ""
            continue
        if m and not comment:
            fence = m.group(1)
            yield number, ""
            continue
        line, comment = blank_comments(line, comment)
        yield number, line


def heading_text(raw):
    """Approximate the rendered text of a heading's inline Markdown."""
    spans = []

    def keep(value):
        spans.append(value)
        return f"\0{len(spans) - 1}\0"

    # Code-span content and backslash-escaped punctuation are literal: hide
    # them from the emphasis and tag rules.
    text = CODE_SPAN.sub(lambda m: keep(m.group(2).strip()), raw)
    text = re.sub(r"\\([!-/:-@\[-`{-~])", lambda m: keep(m.group(1)), text)
    text = re.sub(r"!?\[([^\]]*)\]\([^)]*\)", r"\1", text)
    text = re.sub(r"!?\[([^\]]*)\]\[[^\]]*\]", r"\1", text)
    text = re.sub(r"<[^>]+>", "", text)
    text = UNDERSCORE_EMPHASIS.sub(r"\2", text)
    text = html.unescape(text)
    return re.sub(r"\0(\d+)\0", lambda m: spans[int(m.group(1))], text)


def slug(text):
    """GitHub's heading slug: lower-case, punctuation dropped, spaces to hyphens."""
    out = []
    for ch in text.strip().lower():
        if ch in " -_" or ch.isalnum() or unicodedata.category(ch).startswith("M"):
            out.append("-" if ch == " " else ch)
    return "".join(out)


def anchors(text):
    """Return the set of anchors a Markdown document defines."""
    found = set()
    seen = collections.Counter()

    def add(raw):
        base = slug(heading_text(raw))
        name = base if not seen[base] else f"{base}-{seen[base]}"
        seen[base] += 1
        found.add(name)

    previous = ""
    for _, line in prose_lines(text):
        for a in HTML_ANCHOR.findall(line):
            found.add(a)
        # Headings inside a blockquote still get an id on GitHub.
        atx = ATX.match(BLOCKQUOTE.sub("", line))
        if atx:
            add(atx.group(2) or "")
            previous = ""
            continue
        if SETEXT.match(line) and previous.strip() and not previous.lstrip().startswith(("|", ">", "-", "*", "+")):
            add(previous.strip())
            previous = ""
            continue
        previous = line
    return found


def targets(text):
    """Yield (line number, raw target) for every link in a Markdown document."""
    for number, line in prose_lines(text):
        line = CODE_SPAN.sub(lambda s: " " * len(s.group(0)), line)
        for m in INLINE.finditer(line):
            yield number, m.group(1)
        d = REFERENCE_DEF.match(line)
        if d:
            yield number, d.group(1)


def tracked_files(root):
    """Return {path: is_symlink} for every file git tracks under root."""
    out = subprocess.run(
        ["git", "ls-files", "-s", "-z"], cwd=root, capture_output=True, check=True
    ).stdout.decode("utf-8")
    files = {}
    for entry in filter(None, out.split("\0")):
        meta, path = entry.split("\t", 1)
        files[path] = meta.startswith("120000")
    return files


def check(root):
    files = tracked_files(root)
    tracked = set(files)
    dirs = {""}
    for f in files:
        parent = posixpath.dirname(f)
        while parent not in dirs:
            dirs.add(parent)
            parent = posixpath.dirname(parent)
    anchor_cache = {}

    def anchors_of(path):
        if path not in anchor_cache:
            anchor_cache[path] = anchors((root / path).read_text(encoding="utf-8"))
        return anchor_cache[path]

    errors = []
    checked = 0
    # A tracked symlink is a link target, but not a document to check: GitHub
    # shows its target path, not the content it points at.
    sources = sorted(p for p, link in files.items() if p.endswith(".md") and not link and not excluded(p))
    for source in sources:
        text = (root / source).read_text(encoding="utf-8")
        for number, raw in targets(text):
            target = raw[1:-1] if raw.startswith("<") and raw.endswith(">") else raw
            if not target or SCHEME.match(target) or target.startswith("//"):
                continue
            checked += 1
            path_part, _, fragment = target.partition("#")
            path_part = urllib.parse.unquote(path_part.split("?", 1)[0])
            where = f"{source}:{number}"
            if path_part:
                base = "" if path_part.startswith("/") else posixpath.dirname(source)
                resolved = posixpath.normpath(posixpath.join(base, path_part.lstrip("/")))
                if resolved == ".":
                    resolved = ""
                if resolved.startswith("../") or resolved == "..":
                    errors.append(f"{where}: link leaves the repository: {target}")
                    continue
                if resolved not in tracked and resolved not in dirs:
                    errors.append(f"{where}: missing link target: {target}")
                    continue
            else:
                resolved = source
            if fragment and resolved.endswith(".md") and resolved in tracked:
                wanted = urllib.parse.unquote(fragment)
                defined = anchors_of(resolved)
                if wanted not in defined and wanted.lower() not in defined:
                    errors.append(f"{where}: missing anchor #{fragment} in {resolved}")
    return checked, errors


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("--root", type=pathlib.Path, default=ROOT, help="repository root (default: this script's repository)")
    args = p.parse_args(argv)
    checked, errors = check(args.root.resolve())
    if errors:
        for e in errors:
            print("ERROR:", e, file=sys.stderr)
        print(f"{len(errors)} broken link(s) out of {checked} relative link(s) checked", file=sys.stderr)
        return 1
    print(f"Markdown links OK: {checked} relative link(s) checked")
    return 0


if __name__ == "__main__":
    sys.exit(main())
