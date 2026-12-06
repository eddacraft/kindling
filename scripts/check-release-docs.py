#!/usr/bin/env python3
"""Check Kindling's two release records and optionally extract release notes."""
import argparse
import datetime
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
# Any `## [...]` line is a version heading. Its remainder is checked separately,
# so a malformed heading is reported rather than silently skipped.
HEADING = re.compile(r"^## \[([^\]]+)\](.*)$", re.M)
HEADING_DATE = re.compile(r"(?: - (\d{4}-\d{2}-\d{2}))?\s*")
LINKS = {
    "CHANGELOG.md": "ENGINEERING-HISTORY.md",
    "ENGINEERING-HISTORY.md": "CHANGELOG.md",
}

def sections(text):
    """Return (version, date, body, malformed heading or None) per heading."""
    matches = list(HEADING.finditer(text))
    entries = []
    for i, m in enumerate(matches):
        end = matches[i+1].start() if i+1 < len(matches) else len(text)
        suffix = HEADING_DATE.fullmatch(m.group(2))
        date = suffix.group(1) if suffix else None
        malformed = None if suffix else m.group(0).rstrip()
        entries.append((m.group(1), date, text[m.end():end].strip(), malformed))
    return entries

def is_calendar_date(value):
    try:
        datetime.date.fromisoformat(value)
    except ValueError:
        return False
    return True

def main():
    p = argparse.ArgumentParser()
    p.add_argument("--release-version", help="require a matching version in both records")
    p.add_argument("--notes-version", help="extract the user-facing section for this version")
    p.add_argument("--notes-output", type=pathlib.Path, help="write extracted notes to this file")
    args = p.parse_args()
    errors = []
    records = {}
    for name, other in LINKS.items():
        text = (ROOT/name).read_text(encoding="utf-8")
        entries = sections(text)
        records[name] = entries
        names = [v for v, _, _, _ in entries]
        if not entries or names[0] != "Unreleased":
            errors.append(f"{name}: first version heading must be [Unreleased]")
        if len(names) != len(set(names)):
            errors.append(f"{name}: duplicate version heading")
        if not re.search(r"\]\(\./"+re.escape(other)+r"\)", text):
            errors.append(f"{name}: missing cross-link to {other}")
        for v,date,_,malformed in entries:
            if malformed:
                errors.append(f"{name}: malformed version heading {malformed!r}")
                continue
            if date and not is_calendar_date(date):
                errors.append(f"{name}: {v} has an impossible release date {date}")
            if v != "Unreleased" and not date:
                errors.append(f"{name}: {v} missing release date")
            if v == "Unreleased" and date:
                errors.append(f"{name}: Unreleased must not have a date")
    a = [(v,d) for v,d,_,_ in records["CHANGELOG.md"]]
    b = [(v,d) for v,d,_,_ in records["ENGINEERING-HISTORY.md"]]
    if a != b:
        errors.append("Release versions/dates or ordering differ between changelog and engineering history")
    if args.release_version and args.release_version not in dict(a):
        errors.append(f"Release {args.release_version} not documented in both files")
    if args.notes_version:
        section = next((body for v,_,body,_ in records["CHANGELOG.md"] if v==args.notes_version), None)
        if not section:
            errors.append(f"No user-facing release notes found for {args.notes_version}")
        elif not args.notes_output:
            errors.append("--notes-output required with --notes-version")
        elif not errors:
            args.notes_output.write_text(section+"\n", encoding="utf-8")
    if errors:
        for e in errors:
            print("ERROR:",e,file=sys.stderr)
        return 1
    print(f"Release docs OK: {len(a)-1} historical versions, matching dates and cross-links")
    return 0

if __name__ == "__main__":
    sys.exit(main())
