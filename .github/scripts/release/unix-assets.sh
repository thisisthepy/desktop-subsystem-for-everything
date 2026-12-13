#!/usr/bin/env bash
# Usage: ./.github/scripts/release/unix-assets.sh names --version <v> [--macos <preset majors>] [--linux <archs>]
#        ./.github/scripts/release/unix-assets.sh check --version <v> [--macos <preset majors>] [--linux <archs>] <folder>
#
# The macOS and Linux files a release of DSA <v> publishes beside the Windows installers, one
# name per line:
#
#   DSA-v<v>-macos-arm64.pkg and .dmg            with --macos: the default macOS package and
#                                                 disk image, which follow the newest Android
#   DSA-v<v>-a<major>-macos-arm64.pkg and .dmg   one pair per preset major --macos names (such
#                                                 as "17 16"), fixed to that Android major
#   DSA-v<v>-linux-<arch>.deb and .rpm            with --linux: the packages of each architecture
#                                                 it names (x64, arm64), as the Windows files
#                                                 name them
#   kernel-source-arm64.tar.gz                    the source of the arm64 guest kernel, whenever the
#                                                 files carry it: with --macos, or --linux naming
#                                                 arm64. A release without it ships a GPL-2.0
#                                                 kernel without its source, so it fails.
#
# The preset majors come from the image list (installer-majors.sh), never from a number written
# here; --macos "" is the default pair alone, as a Development build makes. "check" fails,
# naming each file, when <folder> lacks one of them, holds a .pkg, .dmg, .deb or .rpm with any
# other name, or holds one GitHub cannot take as a release asset (2 GiB or more).

set -euo pipefail

die() {
    echo "unix-assets: $*" >&2
    exit 1
}

# GitHub refuses a release asset of 2 GiB or more.
max_size=$((2 * 1024 * 1024 * 1024))

command="${1:-}"
[[ "$command" == names || "$command" == check ]] || die "usage: unix-assets.sh names|check --version <v> [--macos <majors>] [--linux <archs>] [<folder>]"
shift
version=""
macos=0
majors=""
linux=0
archs=""
dir=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --version) version="$2"; shift 2 ;;
        --macos) macos=1; majors="$2"; shift 2 ;;
        --linux) linux=1; archs="$2"; shift 2 ;;
        -*) die "unknown argument $1" ;;
        *) [[ -z "$dir" ]] || die "name one folder"; dir="$1"; shift ;;
    esac
done
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-dev\.[0-9]+)?$ ]] || die "the version $version is no DSA version"
[[ "$macos" -eq 1 || "$linux" -eq 1 ]] || die "name the files of --macos, --linux or both"

names() {
    local major arch
    if [[ "$macos" -eq 1 ]]; then
        echo "DSA-v$version-macos-arm64.pkg"
        echo "DSA-v$version-macos-arm64.dmg"
        for major in $majors; do
            [[ "$major" =~ ^[1-9][0-9]*$ ]] || die "$major is no Android major"
            echo "DSA-v$version-a$major-macos-arm64.pkg"
            echo "DSA-v$version-a$major-macos-arm64.dmg"
        done
    fi
    if [[ "$linux" -eq 1 ]]; then
        [[ -n "${archs// /}" ]] || die "--linux names no architecture"
        for arch in $archs; do
            case "$arch" in
                x64 | arm64) ;;
                *) die "the Linux architecture is x64 or arm64, not $arch" ;;
            esac
            echo "DSA-v$version-linux-$arch.deb"
            echo "DSA-v$version-linux-$arch.rpm"
        done
    fi
    if [[ "$macos" -eq 1 || " $archs " == *" arm64 "* ]]; then
        echo "kernel-source-arm64.tar.gz"
    fi
}

expected="$(names)"
if [[ "$command" == names ]]; then
    [[ -z "$dir" ]] || die "names takes no folder"
    printf '%s\n' "$expected"
    exit 0
fi

[[ -n "$dir" && -d "$dir" ]] || die "name the folder to check"
problems=()
while read -r name; do
    if [[ ! -f "$dir/$name" ]]; then
        problems+=("$name is missing")
        continue
    fi
    size="$(stat -c %s "$dir/$name" 2>/dev/null || stat -f %z "$dir/$name")"
    if [[ "$size" -eq 0 ]]; then
        problems+=("$name is empty")
    elif [[ "$size" -ge "$max_size" ]]; then
        problems+=("$name is $size bytes, and GitHub takes no release asset of 2 GiB or more")
    fi
done <<<"$expected"
shopt -s nullglob
for file in "$dir"/*.pkg "$dir"/*.dmg "$dir"/*.deb "$dir"/*.rpm; do
    name="$(basename "$file")"
    grep -qxF "$name" <<<"$expected" || problems+=("$name is not a name the release gives its files")
done
if [[ ${#problems[@]} -gt 0 ]]; then
    printf 'unix-assets: %s\n' "${problems[@]}" >&2
    exit 1
fi
echo "unix-assets: $(wc -l <<<"$expected") files, each named as the release names it"
