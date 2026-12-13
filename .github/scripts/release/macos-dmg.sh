#!/usr/bin/env bash
# Usage: ./.github/scripts/release/macos-dmg.sh check <disk image> <package>
#        ./.github/scripts/release/macos-dmg.sh pairs <folder>
#
# Checks that a macOS disk image installs what the installer package of the same name installs:
# it holds that very package, byte for byte, as Install DSA.pkg, and no app or other package a
# user could install instead (DSA.app alone would install DSA without its configuration and
# Android image, and the agent would end at once). "pairs" checks every .dmg in <folder>
# against the .pkg of its name, and fails when one has no .pkg.
#
# A disk image is mounted read only with hdiutil (macOS). A folder given in its place is taken
# as the disk image's contents, which is how the checks are tested on any system.

set -euo pipefail

die() {
    echo "macos-dmg: $*" >&2
    exit 1
}

inner="Install DSA.pkg"

check() {
    local image="$1" package="$2"
    [[ -f "$package" ]] || die "$(basename "$image") has no package $(basename "$package") to install the same thing as"
    local volume mount=""
    if [[ -d "$image" ]]; then
        volume="$image"
    else
        [[ -f "$image" ]] || die "$image is missing"
        mount="$(mktemp -d "${TMPDIR:-/tmp}/dsa-dmg.XXXXXX")"
        hdiutil attach -nobrowse -readonly -noautoopen -mountpoint "$mount" "$image" >/dev/null \
            || die "$(basename "$image") does not mount"
        volume="$mount"
    fi
    local problems=()
    if [[ ! -f "$volume/$inner" ]]; then
        problems+=("$(basename "$image") does not hold $inner")
    elif ! cmp -s "$volume/$inner" "$package"; then
        problems+=("$(basename "$image") holds a $inner that is not $(basename "$package")")
    fi
    local entry name
    for entry in "$volume"/*; do
        [[ -e "$entry" ]] || continue
        name="$(basename "$entry")"
        [[ "$name" == "$inner" ]] && continue
        case "$name" in
            *.app | *.pkg | *.mpkg) problems+=("$(basename "$image") holds $name, which installs something else than $(basename "$package")") ;;
        esac
    done
    if [[ -n "$mount" ]]; then
        hdiutil detach "$mount" >/dev/null || true
        rmdir "$mount" 2>/dev/null || true
    fi
    if [[ ${#problems[@]} -gt 0 ]]; then
        printf 'macos-dmg: %s\n' "${problems[@]}" >&2
        return 1
    fi
    echo "macos-dmg: $(basename "$image") holds $(basename "$package") as $inner"
}

case "${1:-}" in
    check)
        [[ $# -eq 3 ]] || die "usage: macos-dmg.sh check <disk image> <package>"
        check "$2" "$3"
        ;;
    pairs)
        [[ $# -eq 2 && -d "$2" ]] || die "usage: macos-dmg.sh pairs <folder>"
        shopt -s nullglob
        images=("$2"/*.dmg)
        [[ ${#images[@]} -gt 0 ]] || die "$2 holds no disk image"
        failed=0
        for image in "${images[@]}"; do
            check "$image" "${image%.dmg}.pkg" || failed=1
        done
        exit "$failed"
        ;;
    *) die "usage: macos-dmg.sh check <disk image> <package> | pairs <folder>" ;;
esac
