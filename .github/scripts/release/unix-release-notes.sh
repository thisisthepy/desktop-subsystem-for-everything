#!/usr/bin/env bash
# Usage: ./.github/scripts/release/unix-release-notes.sh --version <v> --newest-major <n>
#                                                       --repo-key yes|no <folder>
#
# Prints the release notes' section for the macOS and Linux files in <folder>, named as
# unix-assets.sh names them: what each file is for, that the macOS and Linux hosts are previews,
# that the macOS files are not notarized and how to open them anyway, and whether the Linux
# packages register DSA's package repository (they do once its signing key, the repository
# secret DSA_REPO_GPG_KEY, is set). Only the files in <folder> are named, so the notes never
# name a file the release does not carry.
#
# The section sits between two HTML comments, so publishing it again replaces it.

set -euo pipefail

die() {
    echo "unix-release-notes: $*" >&2
    exit 1
}

version=""
newest=""
repo_key=""
dir=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --version) version="$2"; shift 2 ;;
        --newest-major) newest="$2"; shift 2 ;;
        --repo-key) repo_key="$2"; shift 2 ;;
        -*) die "unknown argument $1" ;;
        *) dir="$1"; shift ;;
    esac
done
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "the version $version is no release version"
[[ "$newest" =~ ^[1-9][0-9]*$ ]] || die "name the newest Android major with --newest-major"
[[ "$repo_key" == yes || "$repo_key" == no ]] || die "--repo-key is yes or no"
[[ -n "$dir" && -d "$dir" ]] || die "name the folder of the packages"

has() {
    [[ -f "$dir/$1" ]]
}

shopt -s nullglob
macos_rows=""
if has "DSA-v$version-macos-arm64.pkg"; then
    macos_rows+="| **DSA-v$version-macos-arm64.pkg** | A Mac with Apple silicon and macOS 13 or later. It installs DSA.app, the newest Android (Android $newest) and the service's configuration; each user's DSA then updates the Android image without asking for a password. |"$'\n'
fi
majors=()
for file in "$dir"/DSA-v"$version"-a*-macos-arm64.pkg; do
    major="$(basename "$file")"
    major="${major#DSA-v$version-a}"
    majors+=("${major%%-*}")
done
# Newest major first, as the Windows table lists them.
while read -r major; do
    [[ -n "$major" ]] || continue
    name="DSA-v$version-a$major-macos-arm64.pkg"
    macos_rows+="| **$name** | The same, with Android $major, and fixed to it: it never moves to a newer Android on its own. |"$'\n'
done < <(printf '%s\n' "${majors[@]+"${majors[@]}"}" | sort -rn)
dmgs=("$dir"/DSA-v"$version"*-macos-arm64.dmg)
if [[ ${#dmgs[@]} -gt 0 ]]; then
    names=""
    for file in "${dmgs[@]}"; do
        names+="${names:+, }**$(basename "$file")**"
    done
    macos_rows+="| $names | The .pkg of the same name inside a disk image: open it and double-click **Install DSA**. It installs the same thing as that .pkg. |"$'\n'
fi
linux_rows=""
for arch in x64 arm64; do
    label="x86_64"
    [[ "$arch" == arm64 ]] && label="ARM64"
    if has "DSA-v$version-linux-$arch.deb"; then
        linux_rows+="| **DSA-v$version-linux-$arch.deb** | Debian and Ubuntu on $label. It carries Android $newest, and the DSA service updates the Android image from then on. |"$'\n'
    fi
    if has "DSA-v$version-linux-$arch.rpm"; then
        linux_rows+="| **DSA-v$version-linux-$arch.rpm** | Fedora and openSUSE on $label. It carries Android $newest, and the DSA service updates the Android image from then on. |"$'\n'
    fi
done
[[ -n "$macos_rows$linux_rows" ]] || die "$dir holds no macOS or Linux file of DSA $version"

echo "<!-- dsa-macos-linux:start -->"
echo "### macOS and Linux (preview)"
echo
echo "The macOS and Linux hosts are previews. They are not finished, and DSA may not work fully on them yet. Windows is the host DSA supports."
echo
echo "| File | For |"
echo "| --- | --- |"
printf '%s%s' "$macos_rows" "$linux_rows"
echo
if [[ -n "$macos_rows" ]]; then
    echo "The macOS files are not signed with an Apple Developer ID and not notarized by Apple, so macOS refuses to open them the first time. On macOS 15 or later, open the file once, then open System Settings, Privacy & Security, and click **Open Anyway** beside its name. On macOS 13 and 14, Control-click the file, choose **Open**, and confirm."
    echo
fi
if [[ -n "$linux_rows" ]]; then
    if [[ "$repo_key" == yes ]]; then
        echo "Opening the .deb or the .rpm installs it through the software center. Installing it registers DSA's signed package repository, so later versions arrive through apt, dnf, zypper and the software center."
    else
        echo "Opening the .deb or the .rpm installs it through the software center. These packages register no package repository yet, as its signing key is not set up, so install a later version from its release the same way."
    fi
    echo
fi
echo "The SHA-256 of every file is in SHA256SUMS.txt."
echo "<!-- dsa-macos-linux:end -->"
