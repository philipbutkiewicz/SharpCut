#!/usr/bin/env python3
"""Copies the shared libraries an ELF program needs, and theirs in turn, into a
folder, and their licences into another. Mirrors bundle-dylibs.py:
- libraries from the FFmpeg prefix: the prefix's `licenses` folder is copied whole;
- the base system (SYSTEM) is left to the user's machine;
- libraries from Debian packages (DISTRO): the package's copyright file, the licence
  texts it refers to in /usr/share/common-licenses, and a source line in LIBRARY-SOURCES.txt;
- anything else stops the script: add its handling here.
A missing licence file stops the script. Also writes a `copyright` file (DEP-5) that carries the
licences of the bundled libraries on its own: minimal Ubuntu images install no other file of
/usr/share/doc.
With --fallback, copies libraries of this system that FFmpeg opens at run time where the user's system
lacks them (scripts/ffmpeg-patches/implib.c), with the same licence handling.
Usage: bundle-libs-linux.py <program> <library folder> <licence folder> <FFmpeg prefix>
       bundle-libs-linux.py --fallback <folder> <licence folder> <soname>..."""
import html
import os
import pathlib
import re
import shutil
import subprocess
import sys

# Taken from the user's system: they must match its kernel, drivers and display server.
SYSTEM = re.compile(
    r"^(linux-vdso|ld-linux|libc|libm|libmvec|libdl|libpthread|librt|libresolv|libutil|libgcc_s|libstdc\+\+"
    r"|libGL|libEGL|libGLX|libGLdispatch|libvulkan|libdrm|libwayland|libxcb|libX11|libXau|libXdmcp"
    r"|libxkbcommon|libasound|libpulse|libpipewire|libudev|libva|libfontconfig|libfreetype)[.-]"
)
# From Ubuntu packages; bundled with the package's copyright file.
DISTRO = re.compile(r"^(libgomp)[.-]")


def needed(path, prefix):
    # Without the prefix on the search path ldd reports FFmpeg as "not found".
    env = dict(os.environ, LD_LIBRARY_PATH=f"{prefix}/lib")
    out = subprocess.run(["ldd", str(path)], capture_output=True, text=True, check=True, env=env).stdout
    # ldd is transitive: keep only what the file itself lists, so the dependencies of host libraries
    # (fontconfig pulling libexpat, libpng and so on) stay with the host.
    dump = subprocess.run(["objdump", "-p", str(path)], capture_output=True, text=True, check=True).stdout
    direct = set(re.findall(r"^\s*NEEDED\s+(\S+)", dump, re.M))
    for line in out.splitlines():
        if "not found" in line:
            sys.exit(f"{path}: {line.strip()}")
        m = re.match(r"\s*(\S+) => (\S+) ", line)
        if m and m.group(1) in direct:
            yield m.group(1), pathlib.Path(m.group(2))


def package_of(path):
    r = subprocess.run(["dpkg", "-S", str(path.resolve())], capture_output=True, text=True)
    return r.stdout.split(":")[0] if r.returncode == 0 else None


def common_licences(notice, licences):
    """Debian copyright files only point at the GPL, LGPL and Apache texts: ship them too."""
    for name in set(re.findall(r"/usr/share/common-licenses/([\w.+-]*[\w+])", notice.read_text(errors="replace"))):
        text = pathlib.Path("/usr/share/common-licenses") / name
        if not text.is_file():
            sys.exit(f"{notice} refers to {text}, which is missing")
        (licences / "common-licenses").mkdir(exist_ok=True)
        shutil.copyfile(text, licences / "common-licenses" / name)


def source_lines(packages):
    pairs = (line.split("=", 1) for line in pathlib.Path("/etc/os-release").read_text().splitlines() if "=" in line)
    os_release = {k: v.strip('"') for k, v in pairs}
    lines = []
    for package, files in sorted(packages.items()):
        query = "${Version}\\n${source:Package}\\n${source:Version}"
        version, source, source_version = subprocess.run(
            ["dpkg-query", "-W", f"-f={query}", package], capture_output=True, text=True, check=True
        ).stdout.split("\n")
        lines.append(f"{package} {version}: {', '.join(sorted(files))}")
        lines.append(f"  source package: {source} {source_version} ({os_release.get('PRETTY_NAME', 'unknown')})")
        if os_release.get("ID") == "ubuntu":
            lines.append(f"  source: https://launchpad.net/ubuntu/+source/{source}/{source_version}")
    return "".join(f"{line}\n" for line in lines)


def ship_licence(name, path, licences):
    """Copies the licence of the package the library is from, and returns the package."""
    package = package_of(path)
    notice = pathlib.Path("/usr/share/doc") / (package or "-") / "copyright"
    if not notice.is_file():
        sys.exit(f"no licence file for {name} (package {package})")
    (licences / package).mkdir(exist_ok=True)
    shutil.copyfile(notice, licences / package / "copyright")
    common_licences(notice, licences)
    return package


def indented(text):
    return "".join(f" {line.rstrip()}\n" if line.strip() else " .\n" for line in text.strip("\n").splitlines())


def compiled_in(folder):
    """The licence texts of the FFmpeg prefix, each once."""
    names = {}
    for file in sorted(path for path in folder.rglob("*") if path.is_file() and path.name != "LIBRARY-SOURCES.txt"):
        name = str(file.parent.relative_to(folder)).replace("/crates/", "/")
        text = file.read_text(errors="replace")
        if file.suffix == ".html":
            text = re.sub(r"\n\s*\n+", "\n\n", html.unescape(re.sub(r"<style.*?</style>|<[^>]+>", "", text, flags=re.S)))
        names.setdefault(text, {})[name] = None
    return "\n".join(f"{', '.join(owners)}:\n\n{text}" for text, owners in names.items())


def copyright_file(ffmpeg_files, packages, licences, prefix):
    common = "/usr/share/common-licenses"
    comment = (
        "Contains Rust crates (texts in RUST-CRATES.txt and under Help > Licenses), ONNX Runtime 1.31\n"
        "(MIT, Copyright (c) Microsoft Corporation) and Slint (used under GPL-3.0-only)."
    )
    stanzas = [
        "Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/\n"
        "Upstream-Name: SharpCut\nSource: https://github.com/philipbutkiewicz/SharpCut\n",
        "Files: *\nCopyright: 2021-2026 Conflagrate\nLicense: GPL-3\n",
        "Files: usr/lib/sharpcut/sharpcut\nCopyright: 2021-2026 Conflagrate and the authors of what is linked in\n"
        f"License: GPL-3\nComment:\n{indented(comment)}",
    ]
    names = "\n ".join(f"usr/lib/sharpcut/lib/{name}" for name in sorted(ffmpeg_files))
    text = "FFmpeg and the libraries linked into these files:\n\n" + compiled_in(prefix / "licenses")
    stanzas.append(
        f"Files: {names}\nCopyright: 2000-2026 the FFmpeg developers and the holders named below\n"
        f"License: GPL-3+\nComment:\n{indented(text)}"
    )
    for package, files in sorted(packages.items()):
        stanzas.append(files_stanza(package, [f"lib/{name}" for name in files]))
    stanzas.append(f"License: GPL-3\n The full text is in {common}/GPL-3.\n")
    stanzas.append(f"License: GPL-3+\n Version 3 or later. The text of version 3 is in {common}/GPL-3.\n")
    stanzas += [licence_stanza(package, licences) for package in sorted(packages)]
    (licences / "copyright").write_text("\n".join(stanzas))


def files_stanza(package, files):
    names = "\n ".join(f"usr/lib/sharpcut/{name}" for name in sorted(files))
    return f"Files: {names}\nCopyright: the holders named in the licence text\nLicense: {package}\n"


def licence_stanza(package, licences):
    return f"License: {package}\n{indented((licences / package / 'copyright').read_text(errors='replace'))}"


def dawn(libs, licences):
    """Dawn is loaded at run time, so it is not found by walking the program: package-linux.sh puts it in."""
    if not (libs / "libwebgpu_dawn.so").is_file():
        return
    source = pathlib.Path(__file__).resolve().parent.parent / "packaging" / "linux" / "dawn"
    shutil.copytree(source / "licenses", licences / "dawn")
    with open(licences / "LIBRARY-SOURCES.txt", "a") as sources:
        sources.write((source / "SOURCES.txt").read_text())
    text = "\n".join(f"{file.stem}:\n\n{file.read_text()}" for file in sorted((licences / "dawn").iterdir()))
    with open(licences / "copyright", "a") as copyright:
        copyright.write("\n" + files_stanza("Dawn", ["lib/libwebgpu_dawn.so"]) + "\nLicense: Dawn\n" + indented(text))


def fallback(folder, licences, *names):
    folder, licences = pathlib.Path(folder), pathlib.Path(licences)
    folder.mkdir()
    out = subprocess.run(["/sbin/ldconfig", "-p"], capture_output=True, text=True, check=True).stdout
    found = dict(re.findall(r"^\s*(\S+) \(.*\) => (/\S+)$", out, re.M))
    packages, files = {}, {}
    for name in names:
        if name not in found:
            sys.exit(f"{name} is not installed")
        path = pathlib.Path(found[name])
        package = ship_licence(name, path, licences)
        shutil.copyfile(path, folder / name)
        packages.setdefault(package, []).append(name)
        files.setdefault(package, []).append(f"{folder.name}/{name}")
    with open(licences / "LIBRARY-SOURCES.txt", "a") as sources:
        sources.write(source_lines(packages))
    with open(licences / "copyright", "a") as copyright:
        for package in sorted(packages):
            copyright.write("\n" + files_stanza(package, files[package]) + "\n" + licence_stanza(package, licences))


def main(program, libs, licences, prefix):
    libs, licences, prefix = pathlib.Path(libs), pathlib.Path(licences), pathlib.Path(prefix).resolve()
    if not (prefix / "licenses").is_dir():
        sys.exit(f"no licenses folder in {prefix}")
    shutil.copytree(prefix / "licenses", licences, dirs_exist_ok=True)
    queue, seen = [pathlib.Path(program)], set()
    packages, ffmpeg_files = {}, []
    while queue:
        for name, path in needed(queue.pop(), prefix):
            if name in seen or SYSTEM.match(name):
                continue
            seen.add(name)
            real = path.resolve()
            if not real.is_relative_to(prefix):
                if not DISTRO.match(name):
                    sys.exit(f"{real} is not from {prefix} or a known distribution library: add its licence handling here")
                packages.setdefault(ship_licence(name, path, licences), []).append(name)
            else:
                ffmpeg_files.append(name)
            shutil.copy2(path, libs / name, follow_symlinks=True)
            queue.append(path)
    with open(licences / "LIBRARY-SOURCES.txt", "a") as sources:
        sources.write(source_lines(packages))
    copyright_file(ffmpeg_files, packages, licences, prefix)
    dawn(libs, licences)


if __name__ == "__main__":
    if len(sys.argv) > 4 and sys.argv[1] == "--fallback":
        fallback(*sys.argv[2:])
    elif len(sys.argv) == 5:
        main(*sys.argv[1:])
    else:
        sys.exit(__doc__)
