#!/usr/bin/env bash
# The notes of a release of DSX.
#
#   release-notes.sh section <version> <changelog>
#       prints what the changelog says of <version>. It fails when the changelog has no such
#       section, an empty one, or one without the day of the release: that is still a draft.
#   release-notes.sh notes <version> <changelog> <folder> [--updates]
#       prints the whole notes: that section, what each file in <folder> (assets.sh) is for, what
#       is not signed, how a newer version is installed, and where the sources are. Only the files
#       that are in <folder> are named. --updates says that the release has lists of releases, from
#       which its DSL updates itself.
set -euo pipefail

die() {
    echo "release-notes.sh: $*" >&2
    exit 1
}

usage="usage: release-notes.sh section <version> <changelog> | notes <version> <changelog> <folder> [--updates]"
command="${1:-}"
version="${2:-}"
changelog="${3:-}"
folder="${4:-}"
updates=""
if [[ "$command:$#" == notes:5 && "${5:-}" == --updates ]]; then
    updates=true
    set -- "${@:1:4}"
fi
case "$command:$#" in
    section:3 | notes:4) ;;
    *) die "$usage" ;;
esac
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "\"$version\" is no version of a release"
[[ -f "$changelog" ]] || die "there is no $changelog"

section() {
    local text
    text="$(awk -v title="## v$version " '
        { sub(/\r$/, "") }
        /^## / { on = index($0, title) == 1; if (on) { print; next } }
        on { print }
    ' "$changelog")"
    [[ -n "$text" ]] || die "$changelog says nothing of version $version"
    [[ "$(head -n 1 <<< "$text")" =~ ^"## v$version ("[0-9]{4}-[0-9]{2}-[0-9]{2}")"$ ]] \
        || die "the section of version $version is a draft: its title is \"$(head -n 1 <<< "$text")\", not \"## v$version (<year>-<month>-<day>)\""
    text="$(tail -n +2 <<< "$text")"
    [[ -n "${text//[[:space:]]/}" ]] || die "$changelog has an empty section for version $version"
    # Without the empty lines before it; the end has none, as $() took them.
    sed '/./,$!d' <<< "$text"
}

told="$(section)"
printf '%s\n' "$told"
[[ "$command" == notes ]] || exit 0

[[ -d "$folder" ]] || die "there is no folder $folder"
begin="DSL-v$version"
row() { [[ ! -f "$folder/$1" ]] || echo "| **$1** | $2 |"; }
rows="$(
    row "$begin-win-x64-setup.exe" "Windows 11 or 10 on x64. Run it."
    row "$begin-win-arm64-setup.exe" "Windows 11 on ARM64. Run it."
    row "$begin-linux-x64.deb" "Debian and Ubuntu on x86_64: \`sudo apt install ./$begin-linux-x64.deb\`"
    row "$begin-linux-x64.rpm" "Fedora and openSUSE on x86_64: \`sudo dnf install ./$begin-linux-x64.rpm\`"
    row "$begin-linux-arm64.deb" "Debian and Ubuntu on ARM64: \`sudo apt install ./$begin-linux-arm64.deb\`"
    row "$begin-linux-arm64.rpm" "Fedora and openSUSE on ARM64: \`sudo dnf install ./$begin-linux-arm64.rpm\`"
    row "$begin-macos-arm64.pkg" "macOS 13 or later on Apple silicon. Open it."
)"
[[ -n "$rows" ]] || die "$folder has no installer of version $version"
dsw="DSW-v$version" dsg="DSG-v$version"
dsw_rows="$(row "$dsw-win-x64-setup.exe" "Windows 11 on x64, version 26H2. Run it.")"
dsg_rows="$(
    row "$dsg-win-x64-setup.exe" "Windows 11 or 10 on x64. Run it."
    row "$dsg-linux-x64.deb" "Debian and Ubuntu on x86_64: \`sudo apt install ./$dsg-linux-x64.deb\`"
    row "$dsg-linux-x64.rpm" "Fedora and openSUSE on x86_64: \`sudo dnf install ./$dsg-linux-x64.rpm\`"
)"
cat <<END

## Install

Each subsystem is installed by itself, and they can be on one computer together.

### DSL: runs Linux apps

| File | For |
| --- | --- |
$rows

Then \`dsl install\` downloads Ubuntu from its publisher, and \`dsl shell\` opens it.
END
if [[ -n "$dsw_rows" ]]; then
    cat <<END

### DSW: to look at, no app runs yet

| File | For |
| --- | --- |
$dsw_rows

Then \`dsw-kernel\` in a new terminal starts the real NT kernel with the files of your own Windows. It
needs Windows Hypervisor Platform ("Turn Windows features on or off"). The first time it gets the
public symbols of that kernel from Microsoft's server. The terminal tells of the start as text: Enter
has it say how the guest stands, and Ctrl+C ends it. Nothing shows the guest's screen. DSW has no file
of Microsoft's in it, and the licence of the Windows it uses is yours.
END
fi
if [[ -n "$dsg_rows" ]]; then
    cat <<END

### DSG: to look at, no app runs yet

| File | For |
| --- | --- |
$dsg_rows

Then \`dsg-kernel\` in a new terminal starts the real XNU, which prints what it does and runs a first
small program of ours. When that program has ended, the kernel stops with a panic, as it has nothing
more to run. On Windows it needs Windows Hypervisor Platform. The kernel is built without the
protection that keeps its types apart, so it is not for a program you do not trust.
END
fi
cat <<END

**These files are not signed.** Your system says that it does not know their publisher. Compare a
file's SHA-256 with SHA256SUMS.txt before you open it.

END
if [[ -n "$updates" ]]; then
    cat <<END
**DSL updates itself.** \`dsl update\` and the settings app find a newer version, check that the
project signed the list that names it, and install it: your distributions stay. DSW and DSG have no
such command. Install a later version of them from its release.
END
else
    cat <<END
**This version does not update itself.** \`dsl update\` and the settings app say that this build
names no list of releases, and DSW and DSG have no such command. Install a later version from its
release: your distributions stay.
END
fi
cat <<END

## Sources

DSX is under the Apache License 2.0. Every package has the licences of all that is in it, and
NOTICE.txt says what that is. The sources that their licences ask for are here:

END
for file in "$folder/$begin-kernel-source-"*; do
    [[ ! -f "$file" ]] || echo "- **$(basename "$file")**: the guest's Linux kernel (GPL 2.0), with how to build it."
done
for file in "$folder/$begin-glibc-source-"*; do
    [[ ! -f "$file" ]] || echo "- **$(basename "$file")**: the GNU C Library inside \`dsl-process\` of the Linux packages (LGPL 2.1)."
done
for file in "$folder/$dsg-kernel-source-"*; do
    [[ ! -f "$file" ]] || echo "- **$(basename "$file")**: XNU as DSG's kernel has it (Apple Public Source License 2.0), with this project's changes and how to build it. Apple's corecrypto is neither in it nor in the kernel."
done
for file in "$folder/$dsg-glibc-source-"*; do
    [[ ! -f "$file" ]] || echo "- **$(basename "$file")**: the GNU C Library inside \`dsg-process\` of the Linux packages (LGPL 2.1)."
done
if [[ -f "$folder/$begin-win-x64-setup.exe" || -f "$folder/$begin-win-arm64-setup.exe" ]]; then
    pin="$(dirname "${BASH_SOURCE[0]}")/../../../subsystems/dsl/host/packaging/windows/winfsp.json"
    release="$(sed -n 's/.*"release": *"\([^"]*\)".*/\1/p' "$pin")"
    [[ -n "$release" ]] || die "$pin names no release of WinFsp"
    cat <<END

The setup.exe of DSL also installs [WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos](https://github.com/winfsp/winfsp),
unchanged and under its own licence. Its source is [here](https://github.com/winfsp/winfsp/tree/$release).
END
fi
cat <<'END'

Linux is the registered trademark of Linus Torvalds in the U.S. and other countries. Microsoft and
Windows are trademarks of the Microsoft group of companies. macOS is a trademark of Apple Inc.,
registered in the U.S. and other countries. Ubuntu is a registered trademark of Canonical Ltd. DSX
is not affiliated with, endorsed by or sponsored by any of them.
END
