#!/usr/bin/env python3
"""Collects the licence texts of the libraries linked statically into BtbN's win64 gpl-shared FFmpeg.
Reads the pinned revisions from an unpacked FFmpeg-Builds tag, fetches each source with git (nothing
in it is run) and writes one text file. Needs git, cargo and network access.
Usage: ffmpeg-static-licenses.py <FFmpeg-Builds folder> <empty work folder> <output file>"""
import collections
import json
import pathlib
import re
import subprocess
import sys

builds, work, out = (pathlib.Path(a).resolve() for a in sys.argv[1:4])
# Not linked into the 8.1 Windows DLLs: Linux only, nonfree, disabled, curl (FFmpeg 9), build tools.
SKIP = re.compile(r"xorg|45-x11/|pulseaudio|fdk-aac|zvbi|whisper|libpciaccess|libdrm|50-libcurl/")
NAMES = re.compile(r"^(licen[sc]e|copying|copyright|notice|patents|unlicense|authors\.txt|bsd|mit|apache|ofl|ftl|gpl|lgpl)", re.I)
CODE = re.compile(r"\.(c|h|cc|cpp|py|rs|sh|js|json|yml|yaml|png|svg|cmake|in|spdx|am|m4|xml|def|texi)$|CONTRIBUTIONS", re.I)

texts = collections.defaultdict(list)
libraries, missing = [], []


def git(repo, *args):
    return subprocess.run(["git", "-C", str(repo), "-c", "core.hooksPath=/dev/null", *args],
                          capture_output=True, check=True).stdout


def fetch(name, url, rev):
    repo = work / name
    if not (repo / "FETCH_HEAD").exists() and not (repo / ".git/FETCH_HEAD").exists():
        repo.mkdir(parents=True, exist_ok=True)
        git(repo, "init", "-q")
        git(repo, "remote", "add", "origin", url)
        try:
            git(repo, "fetch", "-q", "--depth", "1", "--filter=blob:none", "origin", rev)
        except subprocess.CalledProcessError:
            git(repo, "fetch", "-q", "--filter=blob:none", "--tags", "origin")
            git(repo, "update-ref", "FETCH_HEAD", git(repo, "rev-parse", f"{rev}^{{commit}}").decode().strip())
    return repo


def tree(repo):
    """path -> (kind, object id) at the fetched revision."""
    rows = git(repo, "ls-tree", "-r", "-z", "FETCH_HEAD").decode(errors="replace").split("\0")
    return {path: tuple(meta.split()[1:3]) for meta, path in (r.split("\t", 1) for r in rows if r)}


def show(repo, path):
    return git(repo, "show", f"FETCH_HEAD:{path}").decode(errors="replace")


def collect(name, url, rev, headers=()):
    try:
        repo = fetch(name, url, rev)
        files = tree(repo)
        found = [p for p, (kind, _) in files.items()
                 if kind == "blob" and p.count("/") <= 3 and not CODE.search(p)
                 and (NAMES.match(p.rsplit("/", 1)[-1]) or re.match(r"(LICENSES|licenses)/", p))
                 and not re.search(r"(^|/)(tests?|testdata|examples|doc/.*\.html)/", p)]
        for path in found:
            texts[show(repo, path).strip()].append(f"{name}: {path}")
        # Header-only projects state their licence in the header itself.
        for header in headers:
            comment = re.search(r"/\*.*?\*/", show(repo, header), re.S)
            texts[comment[0]].append(f"{name}: {header}")
        libraries.append(f"{name}  {url} @ {rev}")
        if not found and not headers:
            missing.append(f"{name}: no licence file in {url} @ {rev}")
        print(name, len(found), flush=True)
        return repo, files
    except subprocess.CalledProcessError as error:
        missing.append(f"{name}: could not be fetched from {url} @ {rev}")
        print("FAILED", name, error.stderr.decode(errors="replace")[-300:], flush=True)
        return None, {}


def svn(name, url, rev):
    """Licence files of a Subversion source, read over HTTP at the pinned revision."""
    repository, path = url.split("/trunk/", 1) if "/trunk/" in url else (url, "")
    pinned = f"{repository}/!svn/bc/{rev}/trunk/{path}".rstrip("/")
    found = 0
    for file in ("COPYING", "LICENSE"):
        run = subprocess.run(["curl", "-sfL", "-u", "anonymous:", f"{pinned}/{file}"], capture_output=True)
        if run.returncode == 0:
            texts[run.stdout.decode(errors="replace").strip()].append(f"{name}: {file}")
            found += 1
    libraries.append(f"{name}  {url} @ r{rev}")
    if not found:
        missing.append(f"{name}: no licence file in {url} r{rev}")
    print(name, found, flush=True)


def submodules(name, repo, files, only=None):
    if repo is None or ".gitmodules" not in files:
        return
    urls = dict(re.findall(r"path\s*=\s*(\S+)\s+url\s*=\s*(\S+)", show(repo, ".gitmodules")))
    for path, url in urls.items():
        if path in files and (only is None or path in only):
            collect(f"{name}-{path.rsplit('/', 1)[-1]}", url, files[path][1])


def rust(name, repo, package):
    """Licences of the crates a Rust library links."""
    git(repo, "checkout", "-q", "FETCH_HEAD")
    empty = work / "empty"
    empty.mkdir(exist_ok=True)
    meta = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1", "--filter-platform", "x86_64-pc-windows-gnu",
         "--manifest-path", str(repo / "Cargo.toml")], cwd=empty))
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    stack = [i for i in meta["workspace_members"] if packages[i]["name"] in package]
    seen = set(stack)
    while stack:
        for dep in nodes[stack.pop()]["deps"]:
            if any(k["kind"] is None for k in dep["dep_kinds"]) and dep["pkg"] not in seen:
                seen.add(dep["pkg"])
                stack.append(dep["pkg"])
    crates = [packages[i] for i in seen - set(meta["workspace_members"])]
    for p in sorted(crates, key=lambda p: (p["name"], p["version"])):
        label = f"{name} crate {p['name']} {p['version']} ({p['license']})"
        base = pathlib.Path(p["manifest_path"]).parent
        found = [f for f in base.iterdir() if f.is_file() and NAMES.match(f.name) and not CODE.search(f.name)]
        for f in found:
            texts[f.read_text(errors="replace").strip()].append(f"{label}: {f.name}")
        libraries.append(label + ("" if found else f", no licence file; {', '.join(p['authors'])}; {p['repository']}"))
    print(name, "crates", len(crates), flush=True)


for script in sorted((builds / "scripts.d").rglob("*.sh")):
    relative = script.relative_to(builds / "scripts.d").as_posix()
    if SKIP.search(relative):
        continue
    source = script.read_text()
    name = re.sub(r"^\d+-|\.sh$", "", script.name)
    if name == "freetype" and relative.endswith("25-freetype.sh"):
        continue
    for suffix in ["", "2", "3"]:
        url = re.search(rf'^SCRIPT_REPO{suffix}="([^"]+)"', source, re.M)
        rev = re.search(rf'^SCRIPT_(?:COMMIT|REV){suffix}="([^"]+)"', source, re.M)
        if not url or not rev or (suffix and name == "ffnvcodec"):
            continue
        label, url, rev = name + suffix, url[1], rev[1]
        if "svn" in url:
            svn(label, url, rev)
            continue
        headers = {"ffnvcodec": ["include/ffnvcodec/dynlink_cuda.h", "include/ffnvcodec/nvEncodeAPI.h"]}.get(label, ())
        repo, files = collect(label, url, rev, headers)
        if label in ("libjxl", "libplacebo"):
            submodules(label, repo, files, ["third_party/highway"] if label == "libjxl" else None)
        if label == "shaderc" and repo:
            deps = show(repo, "DEPS")
            variables = dict(re.findall(r"'(\w+)':\s*'([^']*)'", deps))
            for dep in ("glslang", "spirv_tools", "spirv_headers"):
                base = {"glslang": "KhronosGroup/glslang", "spirv_tools": "KhronosGroup/SPIRV-Tools",
                        "spirv_headers": "KhronosGroup/SPIRV-Headers"}[dep]
                collect(f"shaderc-{dep}", f"https://github.com/{base}.git", variables[f"{dep}_revision"])
        if label == "rav1e" and repo:
            rust(label, repo, {"rav1e"})
        if label == "librsvg" and repo:
            rust(label, repo, {"librsvg-c", "librsvg", "librsvg_c"})

header = ["Licences of the libraries linked statically into the FFmpeg DLLs (BtbN build scripts "
          + builds.name + ").", "The GCC runtime (libgcc, libstdc++, libgomp) is covered by the GCC Runtime Library Exception.",
          "\n".join(libraries), "Licence texts that could not be included:\n" + ("\n".join(missing) or "none")]
for text, users in sorted(texts.items(), key=lambda t: t[1]):
    header.append("=" * 78 + "\n" + "\n".join(users) + "\n" + "-" * 78 + "\n" + text)
out.write_text("\n\n".join(header) + "\n")
print("\n".join(["MISSING:", *missing]))
