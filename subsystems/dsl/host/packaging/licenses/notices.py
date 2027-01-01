#!/usr/bin/env python3
"""Writes the licences of what an installed DSL, DSW or DSG is made of into a folder.

    notices.py <folder> --version <version> --host <target> --guest <target>
               [--windows] [--glibc <folder>]
    notices.py <folder> --of dsw --version <version> --host <target> --windows
    notices.py <folder> --of dsg --version <version> --host <target> --kernel <folder>
               [--windows] [--glibc <folder>]

For DSL it writes:

    NOTICE.txt      what is in it, who made it and where its source is
    LICENSE.txt     DSL's own licence
    gpl-2.0.txt     the licence of the kernel
    crates.txt      every Rust crate in the programs of the host and the guest, with the texts its
                    maker ships with it
    rust-library.html
                    the notices of Rust's standard library, which is in every one of those programs,
                    as the Rust that builds the package comes with them
    guest-libraries.txt
                    the licences of the C libraries in the guest's first files
    graphics.txt    with --windows: the licences of what draws for the apps that use the GPU
    x-server.txt    but on macOS: the licences of the X server for distributions without one, and of its
                    libraries
    wix-ms-rl.txt   with --windows: the licence of the engine of setup.exe
    winfsp.txt      with --windows: the licence of WinFsp
    lgpl-2.1.txt, glibc.txt
                    on Linux: the licence of the C library inside dsl-process, and that library's
                    own notices, from the folder build-guest-process.sh writes (--glibc)

For the others it writes what of that they have, and for DSG the licences that the build of its kernel
puts beside the kernel (--kernel).

The crates are the ones Cargo resolves for the programs that are installed, for the targets those
are built for. One whose licence is not among ALLOWED fails the package, and so does one that has to
be shipped with a text and has none.
"""

import argparse
import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[4]
REPOSITORY = "https://github.com/thisisthepy/desktop-subsystem-for-everything"
# The packages whose programs are installed, by the workspace they are in and where they run. Those
# of "distribution" are linked with the C library of the distributions, not with the guest's own.
PROGRAMS = {
    "dsx": {"host": ["dsx-process"]},
    "subsystems/dsl": {
        "host": ["dsl-host-core", "dsl-host-cuda", "dsl-host-kernel"],
        "windows": ["dsl-setup-actions", "dsl-gfx"],
        "guest": ["dsl-init", "dsl-integration", "dsl-run"],
        "distribution": ["dsl-compositor", "dsl-guest-cuda", "dsl-guest-nvml", "dsl-guest-cuda-manager", "dsl-guest-cuda-services"],
    },
    # On the other hosts the settings app is no Rust program.
    "apps/settings/linux": {"linux": ["dsx-settings"]},
}
# The same for the subsystems whose guest has no program of this repository's.
OTHERS = {
    "dsw": {
        "dsx": {"windows": ["dsx-setup-actions"]},
        "subsystems/dsw": {"host": ["dsw-host", "dsw-host-kernel"]},
    },
    "dsg": {
        "dsx": {"windows": ["dsx-setup-actions"]},
        "subsystems/dsg": {"host": ["dsg-host-kernel"]},
    },
}
TEXTS = ("licen", "copying", "notice", "unlicense", "copyright")
# Licences that let a crate be linked into a program under the Apache License 2.0. The GPL, the LGPL
# and the AGPL do not.
ALLOWED = {
    "0BSD", "Apache-2.0", "Apache-2.0 WITH LLVM-exception", "BSD-1-Clause", "BSD-2-Clause",
    "BSD-3-Clause", "BSL-1.0", "CC0-1.0", "ISC", "MIT", "Unicode-3.0", "Unicode-DFS-2016",
    "Unlicense", "Zlib",
}


def metadata(workspace: Path, target: str) -> dict:
    told = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target,
         "--manifest-path", str(workspace / "Cargo.toml")],
        check=True, stdout=subprocess.PIPE, encoding="utf-8")
    return json.loads(told.stdout)


def crates_of(told: dict, programs: list) -> list:
    """The crates from outside this repository that are built into the packages `programs`."""
    packages = {package["id"]: package for package in told["packages"]}
    names = {package["name"]: package["id"] for package in told["packages"] if package["source"] is None}
    missing = [name for name in programs if name not in names]
    if missing:
        sys.exit(f"notices.py: the workspace has no package {', '.join(missing)}")
    needs = {node["id"]: node["deps"] for node in told["resolve"]["nodes"]}
    seen, left = set(), [names[name] for name in programs]
    while left:
        one = left.pop()
        if one in seen:
            continue
        seen.add(one)
        left += [need["pkg"] for need in needs[one]
                 if any(kind["kind"] is None for kind in need["dep_kinds"])]
    return [packages[one] for one in seen if packages[one]["source"] is not None]


def fits(expression: str, licences: set) -> bool:
    """Whether a crate under the SPDX expression can be taken under `licences` alone."""
    # Some crates still write "MIT/Apache-2.0".
    words = re.split(r"(\(|\)|\bAND\b|\bOR\b)", expression.replace("/", " OR "))
    words = [word.strip() for word in words if word.strip()]

    def either(at: int) -> tuple:
        good, at = both(at)
        while at < len(words) and words[at] == "OR":
            other, at = both(at + 1)
            good = good or other
        return good, at

    def both(at: int) -> tuple:
        good, at = one(at)
        while at < len(words) and words[at] == "AND":
            other, at = one(at + 1)
            good = good and other
        return good, at

    def one(at: int) -> tuple:
        if at >= len(words) or words[at] in (")", "AND", "OR"):
            sys.exit(f"notices.py: the licence \"{expression}\" cannot be read")
        if words[at] != "(":
            return words[at] in licences, at + 1
        good, at = either(at + 1)
        if at >= len(words) or words[at] != ")":
            sys.exit(f"notices.py: the licence \"{expression}\" cannot be read")
        return good, at + 1

    good, end = either(0)
    if end != len(words):
        sys.exit(f"notices.py: the licence \"{expression}\" cannot be read")
    return good


def texts_of(crate: dict) -> list:
    """The texts a crate comes with, also those of what it took from others, in its folders."""
    found = []
    for file in sorted(Path(crate["manifest_path"]).parent.rglob("*")):
        if file.is_file() and file.name.lower().startswith(TEXTS) and file.suffix != ".rs":
            found.append(file.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n").strip())
    return found


def crates_text(crates: list) -> str:
    texts, lines, wrong = {}, [], []
    mit = (HERE / "mit.txt").read_text(encoding="utf-8").strip()
    for crate in crates:
        name = f"{crate['name']} {crate['version']}"
        licence = crate["license"]
        if not licence or not fits(licence, ALLOWED):
            wrong.append(f"{name} is under \"{licence or 'no licence it names'}\", which is not in ALLOWED")
            continue
        found = texts_of(crate)
        if not found and fits(licence, {"MIT"}):
            # Its maker left the text out of the crate. The licence asks for it all the same.
            makers = ", ".join(crate["authors"]) or f"the authors of {crate['name']}"
            found = [mit.replace("<makers>", makers)]
        if not found:
            wrong.append(f"{name}, under \"{licence}\", comes without the text of its licence")
        lines.append(f"{name}: {licence} ({crate['repository'] or 'crates.io'})")
        for text in found:
            texts.setdefault(text, []).append(name)
    if wrong:
        sys.exit("\n".join(f"notices.py: {line}" for line in wrong))
    lines.append("")
    for text, of in texts.items():
        lines += ["=" * 80, ", ".join(sorted(set(of))), "=" * 80, "", text, ""]
    return "\n".join(lines)


def rust_notices() -> Path:
    """What Rust comes with for whoever hands on a program with its standard library in it."""
    root = subprocess.run(["rustc", "--print", "sysroot"], check=True, stdout=subprocess.PIPE,
                          encoding="utf-8").stdout.strip()
    file = Path(root) / "share/doc/rust/COPYRIGHT-library.html"
    if not file.is_file():
        sys.exit(f"notices.py: this Rust has no {file}, the notices of its standard library")
    return file


def released(version: str) -> bool:
    return re.fullmatch(r"\d+\.\d+\.\d+", version) is not None


def beside(version: str, name: str) -> list:
    """Where a source is that a release has beside its packages. A development build is published
    nowhere, and the run that made it has the source."""
    if released(version):
        return [f"    {name}, at",
                f"    {REPOSITORY}/releases/tag/v{version}"]
    return ["    an artifact of the run that built this package."]


def glibc_notice(of: str, source: str, target: str, commit: str, version: str) -> list:
    """What the LGPL 2.1 asks of a program that has the library inside it (section 6): that it says
    so, has the licence with it, and that whoever has the program can link it with a changed
    library. The sources of both are offered where the package is (6d)."""
    name, package = source.split()
    processor = "arm64" if target.startswith("aarch64") else "x64"
    return [
        "",
        f"The GNU C Library (glibc), inside {of}-process",
        f"    The program {of}-process uses the GNU C Library and has it inside it. The library is",
        "    under the GNU Lesser General Public License, version 2.1 or later (lgpl-2.1.txt); its",
        "    own notices are in glibc.txt.",
        f"    It is Ubuntu's, unchanged, made from the source package {name} {package}. That",
        "    source is offered beside this package, where this package is downloaded from:",
        *beside(version, f"{of.upper()}-v{version}-glibc-source-{processor}.tar"),
        f"    You may change the library, link {of}-process with it again, and reverse engineer",
        f"    {of}-process to debug such changes. The source of {of}-process is",
        f"    {REPOSITORY}",
        f"    at commit {commit}.",
        f"    In its folder subsystems/{of} this links it with the libc.a in a folder of yours:",
        f"        {of.upper()}_VERSION=<version> cargo rustc --release --target {target} \\",
        f"            -p {of}-host-kernel --bin {of}-process -- \\",
        "            -C target-feature=+crt-static -L native=<folder>",
        f"    The program goes to /usr/lib/{of}/bin/{of}-process.",
        "    The parts of GCC's own library (libgcc, libgcc_eh) that such a program needs are inside it",
        "    too. They are under the GNU General Public License, version 3, with the GCC Runtime Library",
        "    Exception 3.1, which lets them be a part of a program under any licence.",
    ]


RUST = [
    "Rust's standard library, in {}'s programs",
    "    https://github.com/rust-lang/rust, under the Apache License 2.0 or the MIT licence. Its",
    "    notices, and those of what it is made of, are in rust-library.html.",
]
WIX = [
    "",
    "WiX Toolset (the engine of setup.exe), Copyright (c) .NET Foundation and contributors",
    "    https://github.com/wixtoolset/wix, under the Microsoft Reciprocal License",
    "    (wix-ms-rl.txt).",
]


def commit_here() -> str:
    return subprocess.run(["git", "-C", str(ROOT), "rev-parse", "HEAD"], check=True,
                          stdout=subprocess.PIPE, encoding="utf-8").stdout.strip()


def dsw_notice() -> list:
    return [
        "DSW",
        "Copyright ThisIsThePy. Licensed under the Apache License 2.0 (LICENSE.txt).",
        "",
        "An independent open source project, not affiliated with or endorsed by Microsoft. Windows is",
        "a trademark of the Microsoft group of companies.",
        "",
        "Nothing of the guest's system is part of this installation. DSW reads the files of the Windows",
        "that is installed on this computer, or of an image that the user has from Microsoft, and gets",
        "the public symbols of its kernel from Microsoft's server when the user starts it. All of that",
        "is under Microsoft's own terms, and the licence to use it is the user's.",
        "",
        "The driver of the guest's disk, inside dsw-kernel.exe",
        "    It is this project's own (Apache License 2.0), and only the guest loads it. It is signed with",
        "    a certificate that was made for the one build, whose key is gone.",
        "",
    ]


def dsg_notice(version: str) -> list:
    pins = dict(line.split("=", 1) for line in
                (ROOT / "dsx/kernel/xnu/revision").read_text(encoding="utf-8").splitlines()
                if line and not line.startswith("#"))
    return [
        "DSG",
        "Copyright ThisIsThePy. Licensed under the Apache License 2.0 (LICENSE.txt).",
        "",
        "An independent open source project, not affiliated with or endorsed by Apple or Microsoft.",
        "macOS is a trademark of Apple Inc., registered in the U.S. and other countries.",
        "",
        "The guest's kernel (dsg-xnu)",
        "    XNU, Copyright Apple Inc., with changes of this project's. It contains Original Code and",
        "    Modifications of Original Code as defined in and that are subject to the Apple Public",
        "    Source License, version 2.0 (xnu.txt).",
        f"    The original is {pins['xnu_url']}",
        f"    at commit {pins['xnu_revision']}. The changes, and what",
        "    the kernel is built with, are in dsx/kernel/xnu of the repository below, whose history has",
        "    the day of each:",
        f"    {REPOSITORY}",
        f"    at commit {commit_here()}.",
        "    The whole source, as it was changed, is offered beside this package:",
        *beside(version, f"DSG-v{version}-kernel-source-x64.tar.gz"),
        "    Nothing of Apple's corecrypto is in the kernel or in that source.",
        "    It is a program of its own: dsg-kernel loads and runs it, and no program of DSG's is linked",
        "    with it.",
        "",
        "Inside the kernel",
        "    libpthread's kernel part, Copyright Apple Inc., under the same licence (libpthread.txt), from",
        f"    {pins['libpthread_url']}",
        f"    at commit {pins['libpthread_revision']}, unchanged.",
        "    A part of libdispatch, Copyright Apple Inc., under the Apache License 2.0 (LICENSE.txt), from",
        f"    {pins['libdispatch_url']}",
        f"    at commit {pins['libdispatch_revision']}, unchanged.",
        "    BearSSL, Copyright (c) Thomas Pornin, under the MIT licence (bearssl.txt).",
        "    Monocypher, Copyright (c) Loup Vaillant, under the BSD-2-Clause licence or CC0 (monocypher.md).",
        "    Headers of minidarwin, under the MIT licence (minidarwin.txt).",
        "",
        "The first program (dsg-first-program)",
        "    This project's own, which says one line and ends (Apache License 2.0).",
        "",
    ]


def other_notice(of: str, windows: bool, glibc: str, target: str, version: str) -> str:
    """The notice of a subsystem whose guest has no program of this repository's."""
    name = of.upper()
    parts = dsw_notice() if of == "dsw" else dsg_notice(version)
    parts += [f"Rust crates in {name}'s programs", "    crates.txt lists them, with their licences.", "",
              *(line.format(name) for line in RUST)]
    if glibc:
        parts += glibc_notice(of, glibc, target, commit_here(), version)
    return "\n".join(parts + (WIX if windows else [])) + "\n"


def notice(windows: bool, glibc: str, target: str, version: str) -> str:
    processor = "arm64" if target.startswith("aarch64") else "x64"
    kernel = f"macos-{processor}" if "apple" in target else processor
    revision = next(line for line in (ROOT / "dsx/kernel/linux/revision").read_text(encoding="utf-8").splitlines()
                    if line and not line.startswith("#"))
    commit = commit_here()
    parts = [
        "Desktop Subsystem for Linux",
        "Copyright ThisIsThePy. Licensed under the Apache License 2.0 (LICENSE.txt).",
        "",
        "An independent open source project, not affiliated with or endorsed by Microsoft or",
        "Canonical. Linux is a registered trademark of Linus Torvalds. Ubuntu is a registered",
        "trademark of Canonical Ltd.",
        "",
        "No distribution is part of this installation: each is downloaded from its publisher when",
        "the user installs it, and has its own licences inside.",
        "",
        "The guest kernel (vmlinux)",
        "    Linux, under the GNU General Public License, version 2 only (gpl-2.0.txt).",
        "    Its source is Android's common kernel,",
        "    https://android.googlesource.com/kernel/common, at commit",
        f"    {revision},",
        "    with what DSL adds to it and builds it with, in dsx/kernel/linux and",
        "    subsystems/dsl/kernel of",
        f"    {REPOSITORY}",
        f"    at commit {commit}.",
        *(["    All of it, with how to build it, is offered beside this package:",
           *beside(version, f"DSL-v{version}-kernel-source-{kernel}.tar.gz")] if released(version) else []),
        "    It is a program of its own: dsl-kernel loads and runs it, and no program of DSL's is linked",
        "    with it.",
        "",
        "Rust crates in DSL's programs",
        "    crates.txt lists them, with their licences.",
        "",
        *(line.format("DSL") for line in RUST),
        "",
        "musl, LLVM's libunwind and libxkbcommon, in the guest's first files",
        "    guest-libraries.txt has their licences.",
    ]
    if "apple" not in target:
        parts += [
            "",
            "Xwayland, with its libraries and keyboard layouts, in x-server",
            "    It shows the X11 apps of a distribution that has no X server. x-server.txt has the",
            "    licences, and x-server/VERSIONS the versions. It is a program of its own, for the",
            "    distributions, and no program of DSL's is linked with it.",
        ]
    if glibc:
        parts += glibc_notice("dsl", glibc, target, commit, version)
    if windows:
        winfsp = json.loads((HERE.parent / "windows/winfsp.json").read_text(encoding="utf-8"))
        parts += [
            "",
            "gfxstream, Mesa and what they are made of, in dsl-gfx.exe and graphics\\libvulkan_dsl.so",
            "    graphics.txt says which of them is in which, where they are from, and has their licences.",
            "",
            "WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos",
            "    https://github.com/winfsp/winfsp",
            f"    Setup installs its official package, version {winfsp['version']}, unchanged, beside DSL.",
            "    It has its own licence, the GNU General Public License, version 3, with an exception for",
            "    free software (winfsp.txt). Its source is",
            f"    https://github.com/winfsp/winfsp/tree/{winfsp['release']}",
            *WIX,
        ]
    return "\n".join(parts) + "\n"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("folder", type=Path)
    parser.add_argument("--of", choices=("dsl", *OTHERS), default="dsl", help="the subsystem of the package")
    parser.add_argument("--version", required=True, help="the version of the package, as a release has it")
    parser.add_argument("--host", required=True, help="the target of the host's programs")
    parser.add_argument("--guest", help="the target of the guest's programs")
    parser.add_argument("--kernel", type=Path, help="the folder of the licences of DSG's kernel")
    parser.add_argument("--windows", action="store_true", help="also what only setup.exe has")
    parser.add_argument("--glibc", type=Path, help="what build-guest-process.sh says of the C library")
    options = parser.parse_args()
    if (options.of == "dsl") != (options.guest is not None):
        sys.exit("notices.py: --guest is for DSL, and DSL needs it")
    if (options.of == "dsg") != (options.kernel is not None):
        sys.exit("notices.py: --kernel is for DSG, and DSG needs it")
    if ("linux" in options.host) != (options.glibc is not None):
        sys.exit("notices.py: --glibc is for the packages of Linux, where the program of a guest's process has glibc inside it")
    glibc = (options.glibc / "source").read_text(encoding="utf-8").strip() if options.glibc else ""
    if options.glibc and len(glibc.split()) != 2:
        sys.exit(f"notices.py: {options.glibc / 'source'} names no source package and version")
    if not re.fullmatch(r"\d+\.\d+\.\d+(-dev\.\d+)?", options.version):
        sys.exit(f"notices.py: \"{options.version}\" is neither a release's version nor a development build's")
    sides = [("host", options.host)]
    if options.guest:
        sides += [("guest", options.guest), ("distribution", options.guest.replace("-musl", "-gnu"))]
    if options.windows:
        sides.append(("windows", options.host))
    if "linux" in options.host:
        sides.append(("linux", options.host))
    crates = {}
    for workspace, programs in OTHERS.get(options.of, PROGRAMS).items():
        for side, target in sides:
            if side in programs:
                for crate in crates_of(metadata(ROOT / workspace, target), programs[side]):
                    crates[(crate["name"], crate["version"])] = crate
    options.folder.mkdir(parents=True, exist_ok=True)

    def write(name: str, text: str):
        (options.folder / name).write_text(text, encoding="utf-8", newline="\n")

    if options.of == "dsl":
        write("NOTICE.txt", notice(options.windows, glibc, options.host, options.version))
    else:
        write("NOTICE.txt", other_notice(options.of, options.windows, glibc, options.host, options.version))
    write("crates.txt", crates_text([crates[key] for key in sorted(crates)]))
    shutil.copyfile(rust_notices(), options.folder / "rust-library.html")
    shutil.copyfile(ROOT / "LICENSE", options.folder / "LICENSE.txt")
    if options.of == "dsl":
        for text in ("gpl-2.0.txt", "guest-libraries.txt"):
            shutil.copyfile(HERE / text, options.folder / text)
        # On macOS the apps have no windows yet, so there is no X server either.
        if "apple" not in options.host:
            shutil.copyfile(HERE / "x-server.txt", options.folder / "x-server.txt")
    if options.kernel:
        texts = sorted(options.kernel.iterdir())
        if not texts:
            sys.exit(f"notices.py: {options.kernel} has no licence of the kernel")
        for text in texts:
            shutil.copyfile(text, options.folder / text.name)
    if options.glibc:
        shutil.copyfile(HERE / "lgpl-2.1.txt", options.folder / "lgpl-2.1.txt")
        shutil.copyfile(options.glibc / "copyright", options.folder / "glibc.txt")
    if options.windows:
        for text in ("wix-ms-rl.txt", *(["winfsp.txt", "graphics.txt"] if options.of == "dsl" else [])):
            shutil.copyfile(HERE / text, options.folder / text)


if __name__ == "__main__":
    main()
