#!/usr/bin/env python3
"""Prints the entry of RELEASE_NOTES.md for a version: the text below its `# <version>` heading.
Fails when there is none or it is empty. Usage: release-notes.py <version> [notes file]"""
import pathlib
import re
import sys

if len(sys.argv) not in (2, 3):
    sys.exit(__doc__)
version = sys.argv[1]
notes = pathlib.Path(sys.argv[2] if len(sys.argv) == 3 else pathlib.Path(__file__).resolve().parent.parent / "RELEASE_NOTES.md")

entry, fence = None, None
for line in notes.read_text(encoding="utf-8").splitlines():
    # A `# ` line in a code block is not a heading. A block ends at its own marker, at least as long.
    marker = re.match(r" {0,3}(`{3,}|~{3,})(.*)", line)
    if marker:
        if fence is None:
            fence = marker[1]
        elif marker[1].startswith(fence) and not marker[2].strip():
            fence = None
    if fence is None and line.startswith("# "):
        if entry is not None:
            break
        if line[2:].strip() == version:
            entry = []
    elif entry is not None:
        entry.append(line)

if fence:
    sys.exit(f"{notes.name}: a {fence} code block is not closed")
text = "\n".join(entry or []).strip("\n")
if not text.strip():
    sys.exit(f"{notes.name}: no entry for {version}" if entry is None else f"{notes.name}: the entry for {version} is empty")
sys.stdout.reconfigure(encoding="utf-8", newline="\n")
print(text)
