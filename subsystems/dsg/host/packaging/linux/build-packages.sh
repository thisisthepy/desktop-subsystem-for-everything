#!/usr/bin/env bash
# Makes DSG's packages for Linux on x86_64, a .deb and an .rpm, from programs already built:
#
#   build-packages.sh --version <x.y.z[-dev.n]> --out <folder> --programs <folder>
#                     --kernel <folder> --licenses <folder of notices.py>
#
# --kernel is the folder with the kernel that dsx/kernel/xnu/build.sh made (kernel) and the program it
# starts first (first-program, of dsx/kernel/xnu/tests/first_program.py).
#
# Both install the same:
#
#   /usr/lib/dsg/bin/           the programs, the guest's kernel and its first program
#   /usr/bin/dsg-kernel         the command, which starts the kernel
#   /usr/share/doc/<package>/   the licences
#
# DSG has no service and keeps nothing of a user yet, so a removal leaves nothing.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=../../../../../dsx/setup/packages.linux.sh
. "$here/../../../../../dsx/setup/packages.linux.sh"
package=dsg arch=amd64
version= out= programs= kernel= licenses=

die() { echo "build-packages.sh: $*" >&2; exit 1; }

while [[ $# -gt 0 ]]; do
    [[ $# -ge 2 ]] || die "$1 needs a value"
    case "$1" in
        --version) version="$2" ;;
        --out) out="$2" ;;
        --programs) programs="$2" ;;
        --kernel) kernel="$2" ;;
        --licenses) licenses="$2" ;;
        *) die "unknown option $1" ;;
    esac
    shift 2
done
is_version "$version" \
    || die "\"$version\" is neither a release's version (0.1.0) nor a development build's (0.1.0-dev.7)"
architecture "$arch"
[[ -n "$out" ]] || die "name the output folder with --out"

stage="$(mkdir -p "$out" && cd "$out" && pwd)/stage"
out="$(dirname "$stage")"
rm -rf "$stage"
install -d "$stage/usr/lib/dsg/bin" "$stage/usr/bin" "$stage/usr/share/doc/$package"
for program in dsg-kernel dsg-process; do
    [[ -s "$programs/$program" ]] || die "the package would be without $program"
    install -m 0755 "$programs/$program" "$stage/usr/lib/dsg/bin/"
done
# Beside the programs, by the names that dsg-kernel looks for.
[[ -s "$kernel/kernel" ]] || die "the package would be without the guest's kernel"
[[ -s "$kernel/first-program" ]] || die "the package would be without the guest's first program"
[[ "$(od -An -tu2 -j18 -N2 "$kernel/kernel" | tr -d ' ')" = "$machine" ]] || die "$kernel/kernel is not a kernel for $arch"
install -m 0644 "$kernel/kernel" "$stage/usr/lib/dsg/bin/dsg-xnu"
install -m 0644 "$kernel/first-program" "$stage/usr/lib/dsg/bin/dsg-first-program"
ln -s ../lib/dsg/bin/dsg-kernel "$stage/usr/bin/dsg-kernel"
for text in NOTICE.txt LICENSE.txt xnu.txt libpthread.txt bearssl.txt monocypher.md minidarwin.txt lgpl-2.1.txt \
    glibc.txt crates.txt rust-library.html; do
    [[ -s "$licenses/$text" ]] || die "the package would be without $text"
    install -m 0644 "$licenses/$text" "$stage/usr/share/doc/$package/"
done
install -m 0644 "$licenses/NOTICE.txt" "$stage/usr/share/doc/$package/copyright"

glibc="$(oldest_glibc "$stage/usr/lib/dsg/bin/dsg-kernel")"
summary="Starts the real XNU kernel as a program of your computer"
description="DSG is an early version to look at. It starts the real XNU kernel as a program of this
computer, without a virtual machine, and a first small program on it. No app runs
yet. DSG is not affiliated with or endorsed by Apple."
licence="Apache-2.0 AND APSL-2.0 AND MIT AND LGPL-2.1-or-later"
deb_depends="libc6 (>= $glibc), libgcc-s1"
rpm_requires="Requires:       glibc >= $glibc
Requires:       libgcc"
rpm_files="/usr/bin/dsg-kernel
%dir /usr/lib/dsg
/usr/lib/dsg/bin
%doc /usr/share/doc/$package"
deb_recommends= conffiles= after_install= before_upgrade= before_remove= after_remove=
make_packages
