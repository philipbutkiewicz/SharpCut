#!/usr/bin/env python3
"""Copies every non-system dylib an app's executable needs into Contents/Frameworks and rewrites
the load paths. Writes the licences and source links of what they came from: an FFmpeg prefix made
by build-ffmpeg-macos.sh, else Homebrew packages.
Usage: bundle-dylibs.py <app bundle> <licence folder> [FFmpeg prefix]"""
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys

SYSTEM = ("/usr/lib/", "/System/")


def otool(flag, path):
    return subprocess.check_output(["otool", flag, str(path)], text=True)


def deps(path):
    return [line.split(" (")[0].strip() for line in otool("-L", path).splitlines()[1:]]


def rpaths(path):
    return re.findall(r"cmd LC_RPATH\n.*\n\s+path (.*) \(offset", otool("-l", path))


def brew_lib():
    prefix = os.environ.get("HOMEBREW_PREFIX")
    if not prefix and shutil.which("brew"):
        prefix = subprocess.check_output(["brew", "--prefix"], text=True).strip()
    return [prefix + "/lib"] if prefix else []


def resolve(ref, origin):
    here = os.path.dirname(origin)
    if ref.startswith("@loader_path"):
        ref = ref.replace("@loader_path", here)
    elif ref.startswith("@rpath"):
        for rpath in rpaths(origin) + brew_lib():
            candidate = ref.replace("@rpath", rpath.replace("@loader_path", here))
            if os.path.exists(candidate):
                ref = candidate
                break
    if not os.path.exists(ref):
        sys.exit(f"cannot resolve {ref} needed by {origin}")
    return os.path.realpath(ref)


def tool(*args):
    # install_name_tool warns that each rewrite breaks the signature; the script signs afterwards.
    run = subprocess.run(["install_name_tool", *args], capture_output=True, text=True)
    if run.returncode:
        sys.exit(run.stderr)


app, licences = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
exe = app / "Contents/MacOS/SharpCut"
frameworks = app / "Contents/Frameworks"
frameworks.mkdir(exist_ok=True)

bundled = {}  # real source path -> bundled name
changes = {}  # bundled file -> [(old reference, dependency's real path)]
queue = [(exe, str(exe))]
while queue:
    target, origin = queue.pop()
    for ref in deps(origin):
        if ref.startswith(SYSTEM):
            continue
        real = resolve(ref, origin)
        if real == os.path.realpath(origin):
            continue
        if real not in bundled:
            bundled[real] = os.path.basename(ref)
            copy = frameworks / bundled[real]
            shutil.copyfile(real, copy)
            copy.chmod(0o755)
            queue.append((copy, real))
        changes.setdefault(target, []).append((ref, real))

if len(sys.argv) > 3:
    # Opened at run time, from the folder of the FFmpeg libraries.
    moltenvk = pathlib.Path(sys.argv[3]).resolve() / "lib/libMoltenVK.dylib"
    if not moltenvk.is_file():
        sys.exit(f"no {moltenvk}: build FFmpeg again with scripts/build-ffmpeg-macos.sh")
    foreign = [ref for ref in deps(moltenvk)[1:] if not ref.startswith(SYSTEM)]
    if foreign:
        sys.exit(f"{moltenvk} needs {foreign}")
    bundled[str(moltenvk)] = moltenvk.name
    shutil.copyfile(moltenvk, frameworks / moltenvk.name)
    (frameworks / moltenvk.name).chmod(0o755)

for target, refs in changes.items():
    prefix = "@executable_path/../Frameworks" if target == exe else "@loader_path"
    for ref, real in refs:
        tool("-change", ref, f"{prefix}/{bundled[real]}", str(target))
for name in bundled.values():
    tool("-id", f"@rpath/{name}", str(frameworks / name))
for target in [exe, *(frameworks / n for n in bundled.values())]:
    for rpath in rpaths(target):
        if not rpath.startswith(("@", *SYSTEM)):
            tool("-delete_rpath", rpath, str(target))

def check_free(ffmpeg):
    config = subprocess.check_output([str(ffmpeg), "-hide_banner", "-buildconf"], text=True)
    if "--enable-nonfree" in config:
        sys.exit("this FFmpeg build is --enable-nonfree and must not be distributed")
    return config


if len(sys.argv) > 3:
    prefix = pathlib.Path(sys.argv[3]).resolve()
    for real in bundled:
        if not pathlib.Path(real).is_relative_to(prefix / "lib"):
            sys.exit(f"{real} is not from {prefix}: add its licence handling here")
    check_free(prefix / "bin/ffmpeg")
    shutil.copytree(prefix / "licenses", licences, dirs_exist_ok=True)
    print(f"{len(bundled)} libraries from {prefix}")
    sys.exit()

kegs = {}
for real in bundled:
    match = re.match(r"(.*/Cellar/([^/]+)/([^/]+))/", real)
    if not match:
        sys.exit(f"{real} is not a Homebrew library: add its licence handling here")
    kegs[match[2]] = (pathlib.Path(match[1]), match[3])

sources = []
for name, (keg, version) in sorted(kegs.items()):
    formula = (keg / f".brew/{name}.rb").read_text()
    url = re.search(r'^  url "([^"]+)"', formula, re.M)[1]
    pin = re.search(r'^\s+(?:sha256|revision:)\s+"([0-9a-f]+)"', formula, re.M)
    licence = re.search(r"^  license (.+)$", formula, re.M)[1].strip('"')
    receipt = json.loads((keg / "INSTALL_RECEIPT.json").read_text())
    commit = receipt.get("source", {}).get("tap_git_head") or "unknown"
    sources.append(f"{name} {version} ({licence})\n  source: {url}\n  sha256 or commit: {pin[1] if pin else '-'}\n"
                   f"  build recipe: https://github.com/Homebrew/homebrew-core/blob/"
                   f"{commit if commit != 'unknown' else 'HEAD'}/Formula/{name[0]}/{name}.rb")
    files = [f for f in keg.iterdir() if f.is_file()
             and f.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "COPYRIGHT", "NOTICE", "PATENTS", "AUTHORS"))]
    if not files:
        sys.exit(f"no licence file in {keg}")
    folder = licences / name
    folder.mkdir(parents=True, exist_ok=True)
    for f in files:
        shutil.copyfile(f, folder / f.name)

config = check_free(kegs["ffmpeg"][0] / "bin/ffmpeg")
(licences / "LIBRARY-SOURCES.txt").write_text(
    "Libraries in Contents/Frameworks: unmodified Homebrew builds.\n\n" + "\n\n".join(sources)
    + "\n\nFFmpeg build configuration:\n" + config)
print(f"{len(bundled)} libraries from {len(kegs)} packages")
