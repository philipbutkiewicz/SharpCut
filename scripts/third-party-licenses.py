#!/usr/bin/env python3
"""Writes the licence texts of the Rust crates linked for a target. A crate without a licence
file needs its repository's text in packaging/rust-licenses.
Usage: third-party-licenses.py <target triple> <output file>"""
import collections
import json
import pathlib
import re
import subprocess
import sys

target, out = sys.argv[1], sys.argv[2]
root = pathlib.Path(__file__).resolve().parent.parent
meta = json.loads(subprocess.check_output(
    ["cargo", "metadata", "--format-version", "1", "--offline", "--filter-platform", target], cwd=root))
packages = {p["id"]: p for p in meta["packages"]}
nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
stack = [i for i in meta["workspace_members"] if packages[i]["name"] == "sharpcut-app"]
seen = set(stack)
while stack:
    for dep in nodes[stack.pop()]["deps"]:
        if any(k["kind"] in (None, "build") for k in dep["dep_kinds"]) and dep["pkg"] not in seen:
            seen.add(dep["pkg"])
            stack.append(dep["pkg"])

vendored = root / "packaging" / "rust-licenses"
rows, texts, bare = [], collections.defaultdict(list), []
upstream, missing = collections.defaultdict(list), []
prefixes = ("license", "licence", "copying", "notice", "unlicense", "copyright")
for p in sorted((packages[i] for i in seen - set(meta["workspace_members"])), key=lambda p: (p["name"], p["version"])):
    name = f"{p['name']} {p['version']}"
    rows.append(f"{name}: {p['license'] or 'see licence file'}")
    base = pathlib.Path(p["manifest_path"]).parent
    files = [f for f in base.rglob("*")
             if (f.name.lower().startswith(prefixes) or f.parent.name == "LICENSES")
             and f.is_file() and f.suffix not in (".rs", ".png", ".svg")]
    for f in sorted(files):
        texts[f.read_text(encoding="utf-8", errors="replace").strip()].append(f"{name} ({f.relative_to(base).as_posix()})")
    if not files:
        bare.append(f"{name}: {p['license']}; {', '.join(p['authors'])}; {p['repository'] or ''}")
        repo = re.search(r"github\.com/([^/]+)/([^/#]+)", p["repository"] or "")
        text = vendored / f"{repo[1]}--{repo[2].removesuffix('.git')}.txt".lower() if repo else None
        if text and text.is_file():
            upstream[text].append(name)
        else:
            missing.append(f"{name}: {p['repository']}")
if missing:
    sys.exit("No licence text, add to packaging/rust-licenses:\n" + "\n".join(missing))

parts = [f"Rust crates linked into SharpCut ({target}).",
         "Slint is used under GPL-3.0-only (see the SharpCut LICENSE).",
         "\n".join(rows),
         "Crates that ship no licence file (licence, authors, source):\n" + "\n".join(bare)]
for text, users in sorted(texts.items(), key=lambda t: t[1]):
    parts.append("=" * 78 + "\n" + "\n".join(users) + "\n" + "-" * 78 + "\n" + text)
rule = "=" * 78
for text, users in upstream.items():
    parts.append(f"{rule}\n" + "\n".join(users) + "\n" + "-" * 78 + "\n" + text.read_text(encoding="utf-8").strip())
for text in sorted((vendored / "standard").glob("*.txt")):
    parts.append(f"{rule}\nStandard text: {text.stem}\n" + "-" * 78 + "\n" + text.read_text(encoding="utf-8").strip())
pathlib.Path(out).write_text("\n\n".join(parts) + "\n", encoding="utf-8")
print(f"{len(rows)} crates, {len(bare)} without a licence file, covered by packaging/rust-licenses")
