#!/usr/bin/env bash
# Lists the licence of every package reachable through normal and build dependencies from the
# product workspace crates (dev-only dependencies are left out).
# Reads `cargo metadata` offline; needs python3. Usage: scripts/licenses.sh [--list]
set -euo pipefail
cd "$(dirname "$0")/.."
cargo metadata --format-version 1 --offline | python3 -c '
import json, sys, collections
m = json.load(sys.stdin)
pk = {p["id"]: p for p in m["packages"]}
nodes = {n["id"]: n for n in m["resolve"]["nodes"]}
roots = m["workspace_members"]
seen, stack = set(roots), list(roots)
while stack:
    for d in nodes[stack.pop()]["deps"]:
        if any(k["kind"] in (None, "build") for k in d["dep_kinds"]) and d["pkg"] not in seen:
            seen.add(d["pkg"]); stack.append(d["pkg"])
ws = set(m["workspace_members"])
rows = sorted((pk[i]["license"] or "MISSING", pk[i]["name"], pk[i]["version"]) for i in seen if i not in ws)
if "--list" in sys.argv[1:]:
    for l, n, v in rows: print(f"{n} {v}\t{l}")
    sys.exit()
g = collections.defaultdict(list)
for l, n, v in rows: g[l].append(f"{n} {v}")
print(f"{len(rows)} packages outside the workspace")
for l, c in sorted(g.items(), key=lambda x: (-len(x[1]), x[0])):
    print(f"{len(c):4}  {l}")
    if len(c) <= 6: print("        " + ", ".join(c))
' "$@"
