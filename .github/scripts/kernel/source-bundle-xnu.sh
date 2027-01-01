#!/usr/bin/env bash
# Writes the complete source of DSG's kernel as one tarball. A release has it beside the packages: the
# Apple Public Source License 2.0 asks that whoever is given the kernel can get the source of it, with what
# was changed.
#
#   source-bundle-xnu.sh <file>
#
# It runs after dsx/kernel/xnu/build.sh, whose DSX_XNU_WORK has everything that was fetched, with the
# changes in it. The tarball holds:
#
#   xnu/              the kernel's source with this project's changes, as it was compiled
#   <the others>/     what else was fetched to build it, each at its commit and unchanged
#   dsx/kernel/       the changes as patches, the machine layer, the cryptography and the build script
#   README            which commits these are, and how to build the same kernel again
#
# Apple's corecrypto is in none of it: it may not be handed on, and the kernel is not made with it. A file
# of it stops this script.
set -euo pipefail

out="${1:?usage: source-bundle-xnu.sh <file>}"
repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
work="${DSX_XNU_WORK:?DSX_XNU_WORK names the folder that build.sh fetched into}"
here="$repo/dsx/kernel/xnu"
# shellcheck source=../../../dsx/kernel/xnu/revision
. "$here/revision"
others=(libpthread libdispatch availability mig iig minidarwin bearssl monocypher)

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
at() {
    local revision="$1_revision"
    [[ "$(git -C "$2" rev-parse HEAD)" == "${!revision}" ]] || { echo "source-bundle-xnu.sh: $2 is not at ${!revision}" >&2; exit 1; }
}
at xnu "$work/src"
mkdir "$stage/xnu"
# The files as they are now: the changes are not in a commit of theirs.
tar -C "$work/src" --exclude=.git -cf - . | tar -x -C "$stage/xnu"
for name in "${others[@]}"; do
    at "$name" "$work/$name"
    mkdir "$stage/$name"
    git -C "$work/$name" archive --format=tar HEAD | tar -x -C "$stage/$name"
done
git -C "$repo" archive --format=tar HEAD dsx/kernel/xnu dsx/kernel/linux/arch/hosted/include LICENSE | tar -x -C "$stage"

while IFS= read -r -d '' file; do
    if ! cmp -s "$file" "$here/crypto/include/corecrypto/$(basename "$file")"; then
        echo "source-bundle-xnu.sh: ${file#"$stage/"} is of Apple's corecrypto, which may not be handed on" >&2
        exit 1
    fi
done < <(find "$stage" -path '*/corecrypto/*' -type f -print0)

{
    cat <<README
The kernel that DSG runs (dsg-xnu, for x86_64), and all it is built from.

xnu/            Apple's XNU at commit
                $xnu_revision
                ($xnu_url)
                with the changes of dsx/kernel/xnu/patches and the machine layer of
                dsx/kernel/xnu/osfmk/hosted in it, and without Apple's corecrypto
dsx/            what the project changes, adds and builds it with, from commit
                $(git -C "$repo" rev-parse HEAD) of
                https://github.com/thisisthepy/desktop-subsystem-for-everything
README
    for name in "${others[@]}"; do
        url="${name}_url" revision="${name}_revision"
        printf '%-15s %s\n%-15s at commit %s\n' "$name/" "${!url}" "" "${!revision}"
    done
    cat <<README

XNU, its changes, libpthread, availability and mig are under the Apple Public Source License 2.0
(xnu/APPLE_LICENSE), and each other folder has its own licence in it. To build the kernel on Linux on
x86_64, with what the first lines of dsx/kernel/xnu/build.sh name:

    DSX_XNU_TYPES_NOT_KEPT_APART=1 bash dsx/kernel/xnu/build.sh kernel

It gets the same commits from the addresses above, makes xnu/ of them again, and says where the kernel
is. That goes in the place of the dsg-xnu beside DSG's programs.
README
} > "$stage/README"
mkdir -p "$(dirname "$out")"
tar -C "$stage" --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 -czf "$out" \
    xnu "${others[@]}" dsx LICENSE README
ls -l "$out"
