#!/usr/bin/env bash
# The files of a release of DSX, by the names they are published under.
#
#   assets.sh names  --version <v> [--hosts <hosts>]
#   assets.sh gather --version <v> [--hosts <hosts>] <artifacts> <folder>
#   assets.sh check  --version <v> [--hosts <hosts>] <folder>
#   assets.sh sums   --version <v> [--hosts <hosts>] <folder>
#
# names     prints them, one on a line:
#             DSL-v<v>-win-<arch>-setup.exe                windows-<arch>
#             DSL-v<v>-linux-<arch>.deb and .rpm           linux-<arch>
#             DSL-v<v>-macos-arm64.pkg                     macos-arm64
#             DSL-v<v>-kernel-source-<arch>.tar.gz         the source of the guest's kernel in them
#             DSL-v<v>-glibc-source-<arch>.tar             the source of the C library inside the
#                                                          dsl-process of the packages for Linux
#             DSW-v<v>-win-x64-setup.exe                   dsw-windows-x64
#             DSG-v<v>-win-x64-setup.exe                   dsg-windows-x64
#             DSG-v<v>-linux-x64.deb and .rpm              dsg-linux-x64
#             DSG-v<v>-kernel-source-x64.tar.gz            the source of XNU as DSG's kernel has it
#             DSG-v<v>-glibc-source-x64.tar                as DSL's, for dsg-process
#           The three licences ask for the sources (NOTICE.txt in every package), so a release
#           without one of them is not published.
# gather    takes them out of the artifacts of the Installer build (build-installers.yml), each
#           in the folder of its artifact's name, into <folder>.
# check     fails, and names each file, when <folder> lacks one, has one of another name, or has
#           an installer or a package that says another version than <v> of itself.
# sums      checks nothing, and writes SHA256SUMS.txt beside them.
#
# The hosts are all that an installer is built for, DSL's without a name before them. DSW and DSG are for
# the hosts that their kernels start on. On windows-arm64 and macos-arm64 no one has seen
# a distribution start yet, which CHANGELOG.md says.
set -euo pipefail

hosts="windows-x64 windows-arm64 linux-x64 linux-arm64 macos-arm64 dsw-windows-x64 dsg-windows-x64 dsg-linux-x64"
# GitHub refuses a release's file of 2 GiB or more.
most=$((2 * 1024 * 1024 * 1024))

die() {
    echo "assets.sh: $*" >&2
    exit 1
}

command="${1:-}"
case "$command" in
    names | gather | check | sums) shift ;;
    *) die "usage: assets.sh names|gather|check|sums --version <v> [--hosts <hosts>] [<folders>]" ;;
esac
version=
folders=()
while [[ $# -gt 0 ]]; do
    case "$1" in
        --version) version="${2:-}"; shift 2 ;;
        --hosts) hosts="${2:-}"; shift 2 ;;
        -*) die "unknown option $1" ;;
        *) folders+=("$1"); shift ;;
    esac
done
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "\"$version\" is no version of a release"
[[ -n "${hosts// /}" ]] || die "a release is for one host at least"

# Each file: its name, the artifact it is from, and what it is called there. "*" for that packs
# all files of the artifact into one.
listed() {
    local host arch guest
    local begin="DSL-v$version"
    for host in $hosts; do
        arch="${host##*-}"
        guest="$arch"
        [[ "$arch" != x64 ]] || guest=x86_64
        case "$host" in
            windows-x64 | windows-arm64)
                echo "$begin-win-$arch-setup.exe dsl-windows-$arch setup-$version-$arch.exe"
                echo "$begin-kernel-source-$arch.tar.gz dsl-kernel-source-$guest kernel-source.tar.gz"
                ;;
            linux-x64 | linux-arm64)
                local deb="${arch/x64/amd64}"
                echo "$begin-linux-$arch.deb dsl-linux-$deb desktop-subsystem-for-linux_${version}_$deb.deb"
                echo "$begin-linux-$arch.rpm dsl-linux-$deb desktop-subsystem-for-linux-$version-1.${guest/arm64/aarch64}.rpm"
                echo "$begin-kernel-source-$arch.tar.gz dsl-kernel-source-$guest kernel-source.tar.gz"
                echo "$begin-glibc-source-$arch.tar dsl-linux-$deb-glibc-source *"
                ;;
            macos-arm64)
                echo "$begin-macos-$arch.pkg dsl-macos-$arch dsl-$version-macos-$arch.pkg"
                echo "$begin-kernel-source-macos-$arch.tar.gz dsl-kernel-source-$guest-macos kernel-source.tar.gz"
                ;;
            dsw-windows-x64)
                echo "DSW-v$version-win-$arch-setup.exe dsw-windows-$arch dsw-setup-$version-$arch.exe"
                ;;
            dsg-windows-x64)
                echo "DSG-v$version-win-$arch-setup.exe dsg-windows-$arch dsg-setup-$version-$arch.exe"
                echo "DSG-v$version-kernel-source-$arch.tar.gz dsg-kernel-source-$guest kernel-source.tar.gz"
                ;;
            dsg-linux-x64)
                echo "DSG-v$version-linux-$arch.deb dsg-linux-amd64 dsg_${version}_amd64.deb"
                echo "DSG-v$version-linux-$arch.rpm dsg-linux-amd64 dsg-$version-1.$guest.rpm"
                echo "DSG-v$version-kernel-source-$arch.tar.gz dsg-kernel-source-$guest kernel-source.tar.gz"
                echo "DSG-v$version-glibc-source-$arch.tar dsg-linux-amd64-glibc-source *"
                ;;
            *) die "there is no installer for $host" ;;
        esac
    done | sort -u
}
list="$(listed)"
[[ -n "$list" ]] || exit 1

# What an installer or a package says its version is.
version_of() {
    case "$1" in
        # The words of the file's resources are UTF-16: a name, and after it its value.
        *.exe) strings -a -el "$1" | grep -A1 -x ProductVersion | tail -n 1 ;;
        *.deb) dpkg-deb --field "$1" Version ;;
        *.rpm) rpm -qp --nosignature --queryformat '%{VERSION}' "$1" ;;
        *.pkg) bsdtar -xOf "$1" Distribution | sed -n 's/.*<pkg-ref id="org.thisisthepy.dsl" version="\([^"]*\)".*/\1/p' ;;
    esac
}

case "$command" in
    names)
        [[ ${#folders[@]} -eq 0 ]] || die "names takes no folder"
        cut -d' ' -f1 <<< "$list"
        ;;
    gather)
        [[ ${#folders[@]} -eq 2 ]] || die "gather takes the folder of the artifacts and the one to fill"
        from="${folders[0]}"
        into="${folders[1]}"
        mkdir -p "$into"
        missing=()
        while read -r name artifact file; do
            if [[ "$file" == "*" ]]; then
                if [[ -z "$(ls -A "$from/$artifact" 2>/dev/null)" ]]; then
                    missing+=("$name: the artifact $artifact has nothing")
                    continue
                fi
                tar -C "$from/$artifact" --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 -cf "$into/$name" .
            elif [[ -f "$from/$artifact/$file" ]]; then
                cp "$from/$artifact/$file" "$into/$name"
            else
                missing+=("$name: the artifact $artifact has no $file")
            fi
        done <<< "$list"
        if [[ ${#missing[@]} -gt 0 ]]; then
            printf 'assets.sh: %s\n' "${missing[@]}" >&2
            exit 1
        fi
        ;;
    check)
        [[ ${#folders[@]} -eq 1 && -d "${folders[0]}" ]] || die "check takes one folder"
        folder="${folders[0]}"
        wrong=()
        while read -r name _; do
            if [[ ! -s "$folder/$name" ]]; then
                wrong+=("$name is missing or empty")
                continue
            fi
            size="$(wc -c < "$folder/$name")"
            (( size < most )) || wrong+=("$name has $size bytes, and GitHub takes no file of 2 GiB or more")
            case "$name" in
                *.exe | *.deb | *.rpm | *.pkg)
                    says="$(version_of "$folder/$name" || true)"
                    [[ "$says" == "$version" ]] || wrong+=("$name says it is version \"$says\", not $version")
                    ;;
            esac
        done <<< "$list"
        for file in "$folder"/*; do
            name="$(basename "$file")"
            [[ "$name" == SHA256SUMS.txt ]] || cut -d' ' -f1 <<< "$list" | grep -qxF "$name" || wrong+=("$name is no file of this release")
        done
        if [[ ${#wrong[@]} -gt 0 ]]; then
            printf 'assets.sh: %s\n' "${wrong[@]}" >&2
            exit 1
        fi
        echo "assets.sh: $(wc -l <<< "$list") files, all of version $version"
        ;;
    sums)
        [[ ${#folders[@]} -eq 1 && -d "${folders[0]}" ]] || die "sums takes one folder"
        cd "${folders[0]}"
        # Text of the names alone, so that `sha256sum -c` reads it anywhere.
        cut -d' ' -f1 <<< "$list" | while read -r name; do
            printf '%s  %s\n' "$(sha256sum "$name" | cut -d' ' -f1)" "$name"
        done > SHA256SUMS.new
        mv SHA256SUMS.new SHA256SUMS.txt
        cat SHA256SUMS.txt
        ;;
esac
