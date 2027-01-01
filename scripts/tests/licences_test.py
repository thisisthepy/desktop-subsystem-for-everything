# SPDX-License-Identifier: Apache-2.0
"""Everything of others that a package of DSL, DSW or DSG has is in the notices that come with it
(subsystems/dsl/host/packaging/licenses/notices.py), under a licence that goes with the project's.

It asks Cargo which crates the programs are made of, and builds nothing. x-nfr6-licences.test.sh runs
it, and gives it the names of a release's files in RELEASE_FILES.
"""

import importlib.util
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PACKAGING = ROOT / "subsystems/dsl/host/packaging"
SCRIPT = PACKAGING / "licenses/notices.py"
spec = importlib.util.spec_from_file_location("notices", SCRIPT)
notices = importlib.util.module_from_spec(spec)
spec.loader.exec_module(notices)

HOSTS = {
    "windows": ["--windows", "--host", "x86_64-pc-windows-msvc", "--guest", "x86_64-unknown-linux-musl"],
    "linux": ["--host", "aarch64-unknown-linux-gnu", "--guest", "aarch64-unknown-linux-musl"],
    "macos": ["--host", "aarch64-apple-darwin", "--guest", "aarch64-unknown-linux-musl"],
}
# The packages of the subsystems whose guest has no program of this repository's, with their build scripts.
OTHERS = {
    "dsw-windows": ("windows/setup.ps1", ["--of", "dsw", "--windows", "--host", "x86_64-pc-windows-msvc"]),
    "dsg-windows": ("windows/setup.ps1", ["--of", "dsg", "--windows", "--host", "x86_64-pc-windows-msvc"]),
    "dsg-linux": ("linux/build-packages.sh", ["--of", "dsg", "--host", "x86_64-unknown-linux-gnu"]),
}
# What the build of DSG's kernel puts beside it (dsx/kernel/xnu/build.sh).
KERNEL = ("xnu.txt", "libpthread.txt", "bearssl.txt", "monocypher.md", "minidarwin.txt")
# Every package of .NET that a project of the installer names, and the notice that has its licence.
DOTNET = {
    "WixToolset.BootstrapperApplicationApi": "wix-ms-rl.txt",
    "System.Text.Json": "settings/NOTICE.txt",
    "PolySharp": "settings/NOTICE.txt",
    # Of the build alone: nothing of these is in what they build.
    "Microsoft.NETFramework.ReferenceAssemblies": None,
    "ILRepack.Lib.MSBuild.Task": None,
}


def crate(folder, name="thing", licence="MIT", authors=("Ann <ann@example.invalid>",)):
    return {"name": name, "version": "1.0.0", "license": licence, "license_file": None,
            "repository": None, "authors": list(authors), "manifest_path": str(Path(folder) / "Cargo.toml")}


class Crates(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)

    def refused(self, *crates):
        with self.assertRaises(SystemExit) as why:
            notices.crates_text(list(crates))
        return str(why.exception)

    def test_x_nfr6_a_crate_that_does_not_go_with_apache_2_is_refused(self):
        (self.folder / "LICENSE").write_text("a text")
        for licence in ("GPL-2.0-only", "LGPL-2.1-or-later", "AGPL-3.0-only", "MIT AND GPL-3.0-or-later",
                        "GPL-2.0-only WITH Classpath-exception-2.0", "", None):
            self.assertIn("thing 1.0.0", self.refused(crate(self.folder, licence=licence)), licence)

    def test_x_nfr6_a_choice_of_licences_needs_one_that_fits(self):
        for licence in ("MIT", "MIT/Apache-2.0", "MIT OR GPL-3.0-only", "(MIT OR GPL-3.0-only) AND BSD-3-Clause",
                        "Apache-2.0 WITH LLVM-exception OR GPL-2.0-only"):
            self.assertTrue(notices.fits(licence, notices.ALLOWED), licence)
        for licence in ("MIT AND (GPL-3.0-only OR LGPL-2.1-only)", "GPL-3.0-only OR AGPL-3.0-only"):
            self.assertFalse(notices.fits(licence, notices.ALLOWED), licence)
        for licence in ("MIT OR", "(MIT", "MIT)", "AND MIT"):
            with self.assertRaises(SystemExit, msg=licence):
                notices.fits(licence, notices.ALLOWED)

    def test_x_nfr6_the_texts_of_what_a_crate_took_from_others_are_there(self):
        (self.folder / "LICENSE-MIT").write_text("the crate's own")
        (self.folder / "src/part").mkdir(parents=True)
        (self.folder / "src/part/LICENSE").write_text("of another")
        text = notices.crates_text([crate(self.folder)])
        self.assertIn("the crate's own", text)
        self.assertIn("of another", text)

    def test_x_nfr6_a_crate_without_a_text_gets_the_one_it_names_or_is_refused(self):
        text = notices.crates_text([crate(self.folder)])
        self.assertIn("Copyright (c) Ann <ann@example.invalid>", text)
        self.assertIn("Permission is hereby granted", text)
        self.assertNotIn("<makers>", text)
        self.assertIn("without the text", self.refused(crate(self.folder, licence="BSD-3-Clause")))


class Bundles(unittest.TestCase):
    """What is written for the package of each host."""

    @classmethod
    def setUpClass(cls):
        folder = tempfile.TemporaryDirectory()
        cls.addClassCleanup(folder.cleanup)
        cls.folder = Path(folder.name)
        glibc = cls.folder / "glibc"
        glibc.mkdir()
        (glibc / "source").write_text("glibc 2.39-0ubuntu8.6\n")
        (glibc / "copyright").write_text("glibc's own notices\n")
        kernel = cls.folder / "kernel"
        kernel.mkdir()
        for name in KERNEL:
            (kernel / name).write_text(f"{name} of the kernel\n")
        for host, options in {**HOSTS, **{name: options for name, (_, options) in OTHERS.items()}}.items():
            if host.endswith("linux"):
                options = [*options, "--glibc", str(glibc)]
            if host.startswith("dsg"):
                options = [*options, "--kernel", str(kernel)]
            subprocess.run([sys.executable, str(SCRIPT), str(cls.folder / host), "--version", "0.0.1", *options],
                           check=True)

    def read(self, host, name):
        return (self.folder / host / name).read_text(encoding="utf-8")

    def names(self, host):
        return {file.name for file in (self.folder / host).iterdir()}

    def test_x_nfr6_every_package_takes_every_notice(self):
        for host, script in (("windows", "windows/build.ps1"), ("linux", "linux/build-packages.sh"),
                             ("macos", "macos/build-package.sh")):
            text = (PACKAGING / script).read_text(encoding="utf-8")
            for name in self.names(host):
                self.assertIn(name, text, f"{script} does not look for {name}")

        for host, (script, _) in OTHERS.items():
            text = (ROOT / "subsystems" / host[:3] / "host/packaging" / script).read_text(encoding="utf-8")
            for name in self.names(host):
                self.assertIn(name, text, f"{script} of {host[:3]} does not look for {name}")

    def test_x_nfr6_the_kernel_of_dsg_is_there_with_its_licences_and_where_its_source_is(self):
        for host in ("dsg-windows", "dsg-linux"):
            notice = self.read(host, "NOTICE.txt")
            for part in ("Source License, version 2.0 (xnu.txt)", "BearSSL", "Monocypher", "minidarwin", "libdispatch",
                         "Nothing of Apple's corecrypto is in the kernel"):
                self.assertIn(part, notice, host)
            self.assertLessEqual(set(KERNEL), self.names(host), host)
        self.assertIn("GNU C Library", self.read("dsg-linux", "NOTICE.txt"))
        # What is not in it is not named as if it were.
        for host in OTHERS:
            for part in ("WinFsp", "vmlinux", "Canonical"):
                self.assertNotIn(part, self.read(host, "NOTICE.txt"), host)
        self.assertIn("Nothing of the guest's system is part", self.read("dsw-windows", "NOTICE.txt"))

    def test_x_nfr6_what_is_built_into_the_programs_is_named(self):
        for host in HOSTS:
            notice = self.read(host, "NOTICE.txt")
            for part in ("The guest kernel", "Rust's standard library", "musl, LLVM's libunwind and libxkbcommon"):
                self.assertIn(part, notice, host)
            libraries = self.read(host, "guest-libraries.txt")
            for part in ("Rich Felker", "LLVM Exceptions to the Apache 2.0 License", "Daniel Stone"):
                self.assertIn(part, libraries, host)
            self.assertIn("Rust Standard Library", self.read(host, "rust-library.html"))
            crates = self.read(host, "crates.txt")
            # Of the guest's programs, whatever the host.
            for name in ("smithay", "libc"):
                self.assertRegex(crates, rf"(?m)^{name} \S+: ", host)

    def test_x_nfr6_each_host_names_what_it_alone_has(self):
        self.assertRegex(self.read("linux", "crates.txt"), r"(?m)^gtk4 ")
        self.assertRegex(self.read("macos", "crates.txt"), r"(?m)^objc2 ")
        self.assertIn("GNU C Library", self.read("linux", "NOTICE.txt"))
        self.assertIn("GCC Runtime Library", self.read("linux", "NOTICE.txt"))
        self.assertIn("LESSER GENERAL PUBLIC", self.read("linux", "lgpl-2.1.txt").upper())
        self.assertIn("winfsp/tree/v", self.read("windows", "NOTICE.txt"))
        self.assertIn("Free/Libre and Open Source Software", self.read("windows", "winfsp.txt"))
        # What draws for the apps that use the GPU.
        self.assertIn("graphics.txt", self.read("windows", "NOTICE.txt"))
        for part in ("gfxstream", "Mesa", "libdrm", "GLM", "RenderDoc", "ANGLE"):
            self.assertIn(part, self.read("windows", "graphics.txt"))
        for host in ("linux", "macos"):
            self.assertNotIn("WinFsp", self.read(host, "NOTICE.txt"))
            self.assertNotIn("graphics.txt", self.names(host))

    def test_x_nfr6_the_sources_a_notice_offers_are_files_of_the_release(self):
        published = set(os.environ["RELEASE_FILES"].split())
        for host, count in (("windows", 1), ("linux", 2), ("macos", 1)):
            offered = re.findall(r"DSL-v\S+-source-[^\s,]+", self.read(host, "NOTICE.txt"))
            self.assertEqual(len(offered), count, host)
            self.assertLessEqual(set(offered), published, host)
        for host, count in (("dsw-windows", 0), ("dsg-windows", 1), ("dsg-linux", 2)):
            offered = re.findall(r"DS[WG]-v\S+-source-[^\s,]+", self.read(host, "NOTICE.txt"))
            self.assertEqual(len(offered), count, host)
            self.assertLessEqual(set(offered), published, host)

    def test_x_nfr6_every_dotnet_package_is_known(self):
        projects = [*(PACKAGING / "windows").rglob("*.csproj"), *(ROOT / "dsx/setup").rglob("*.csproj"), *(ROOT / "apps/settings/windows").rglob("*.csproj"),
                    *(ROOT / "apps/settings/windows").rglob("*.props"), *(ROOT / "dsx/settings").rglob("*.csproj"),
                    *(ROOT / "dsx/settings").rglob("*.props")]
        found = set()
        for project in projects:
            if ".Tests" not in project.name:
                found |= set(re.findall(r'<PackageReference\s+Include="([^"]+)"', project.read_text(encoding="utf-8")))
        self.assertIn("System.Text.Json", found)
        self.assertEqual(found - DOTNET.keys(), set(), "name them here, with the notice that has their licence")


if __name__ == "__main__":
    unittest.main()
