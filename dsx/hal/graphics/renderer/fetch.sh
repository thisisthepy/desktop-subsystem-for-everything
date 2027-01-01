#!/usr/bin/env bash
# Fetches the pinned gfxstream source and the host build dependencies on Linux, as fetch.ps1
# does on Windows: gfxstream with the host patches, aemu with its patches, and ANGLE's
# headers. The trees go under the repository's ignored .scratch directory.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../../../.." && pwd)"
scratch="${1:-$root/.scratch}"
mkdir -p "$scratch"
scratch="$(cd "$scratch" && pwd)"

gfxstream_dir="$scratch/gfxstream"
aemu_dir="$scratch/aemu"
angle_dir="$scratch/angle"
patch_dir="$root/patches/gfxstream"

# The same revisions fetch.ps1 pins; the two move together.
gfxstream_revision="d047a57228332d995d36600792fa9ccc26cf8ae6"
aemu_revision="3ff20aed307f55bc4ae865373d07bf76c9efa43c"

# A new checkout fetches the pinned commit alone: no build reads the history, and all of it
# took a minute or more to download on every CI run.
checkout() {
    local remote="$1" dir="$2" revision="$3"
    local depth=()
    if [[ ! -d "$dir/.git" ]]; then
        git init -q "$dir"
        git -C "$dir" remote add origin "$remote"
        depth=(--depth 1)
    fi
    git -C "$dir" fetch ${depth[@]+"${depth[@]}"} --no-tags origin "$revision"
    git -C "$dir" checkout --detach "$revision"
    git -C "$dir" reset --hard "$revision"
    git -C "$dir" clean -fdx
}

checkout https://android.googlesource.com/platform/hardware/google/gfxstream \
    "$gfxstream_dir" "$gfxstream_revision"
# The host patches, as fetch.ps1 lists them: 0002, 0003 and 0008 patch Mesa for the guest.
for number in 0001 0004 0005 0006 0007 0009 0010 0011 0012 0013 0014 0015 0016 0017 0018 0019 0020 0021 0022 0023 0024 0025 0026 0027 0028 0029 0030 0031 0032 0033 0034 0035 0036 0037 0038 0039 0040 0041 0042 0043 0044 0045 0046 0047 0048 0049 0050 0051 0052 0053 0054 0055 0056 0057 0058 0059 0060 0061 0062 0063 0064 0065 0066 0067; do
    for patch in "$patch_dir"/"$number"-*.patch; do
        echo "Applying patch: $(basename "$patch")"
        if ! git -C "$gfxstream_dir" apply --recount "$patch"; then
            echo "patch $(basename "$patch") does not apply to gfxstream $gfxstream_revision" >&2
            exit 1
        fi
    done
done

checkout https://android.googlesource.com/platform/hardware/google/aemu \
    "$aemu_dir" "$aemu_revision"
for patch in "$root"/patches/aemu/*.patch; do
    [[ -e "$patch" ]] || continue
    echo "Applying aemu patch: $(basename "$patch")"
    git -C "$aemu_dir" apply --recount "$patch"
done

if [[ ! -d "$angle_dir/.git" ]]; then
    git clone --depth=1 --filter=blob:none --sparse \
        https://android.googlesource.com/platform/external/angle "$angle_dir"
fi
git -C "$angle_dir" sparse-checkout set include

echo "All host dependencies fetched in $scratch."
