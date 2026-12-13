#!/usr/bin/env bash
# Usage: ./.github/scripts/release/take-image.sh --lists <folder> --channel stable|prerelease
#                                                --major <n> --arch x86_64|arm64 --out <folder>
#                                                [--local <image folder>] [--kernel-source <file>]
#
# Fills <out> with the files of one Android image, for the macOS and Linux packages, which carry
# the image their first start boots. The image is the newest of Android <n> for <arch> on the
# signed image list of the channel: images-prerelease.json (images-prerelease-arm64.json) on
# the pre-release channel, which names the stable images too, and images.json
# (images-arm64.json) on the stable one. <lists> holds the lists the release job signed or the
# published ones it verified, so this reads only lists already checked against DSA's key. Each
# file is downloaded from where the list says and checked against the size and SHA-256 the list
# gives, so a package never carries a file the list does not vouch for.
#
# --local names an image folder this run made and kept as an artifact (a Development build's,
# whose list points at the run and serves nothing). When it is the image asked for, its files
# are taken from there, hard linked, instead of being downloaded.
#
# --kernel-source writes the source of the guest kernel the image carries to <file>: the
# kernel-source.tar.gz the kernel build made, which the image's release (or the --local folder)
# holds beside the image, so a package that ships the kernel ships its source too. The kernel's
# SHA-256 is kept beside it (<file>.kernel-sha256), and taking a second image whose kernel is
# another one fails: one source file per architecture then would not cover every kernel shipped.
#
# Prints the image's version.

set -euo pipefail

die() {
    echo "take-image: $*" >&2
    exit 1
}

sha256() {
    (sha256sum "$1" 2>/dev/null || shasum -a 256 "$1") | cut -d' ' -f1
}

lists=""
channel=""
major=""
arch=""
out=""
local_dir=""
kernel_source=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --lists) lists="$2"; shift 2 ;;
        --channel) channel="$2"; shift 2 ;;
        --major) major="$2"; shift 2 ;;
        --arch) arch="$2"; shift 2 ;;
        --out) out="$2"; shift 2 ;;
        --local) local_dir="$2"; shift 2 ;;
        --kernel-source) kernel_source="$2"; shift 2 ;;
        *) die "unknown argument $1" ;;
    esac
done
[[ "$major" =~ ^[1-9][0-9]*$ ]] || die "name the Android major with --major"
case "$arch" in
    x86_64) suffix=""; kernel=bzImage ;;
    arm64) suffix="-arm64"; kernel=Image ;;
    *) die "the architecture is x86_64 or arm64, not $arch" ;;
esac
case "$channel" in
    stable | prerelease) ;;
    *) die "the channel is stable or prerelease, not $channel" ;;
esac
[[ -n "$out" ]] || die "name the output folder with --out"
rm -rf "$out"
mkdir -p "$out"

# keep_source <version> <source file>: puts the kernel's source at --kernel-source, once per
# kernel.
keep_source() {
    local version="$1" source="$2"
    [[ -n "$kernel_source" ]] || return 0
    [[ -s "$source" ]] || die "the image $version comes without the source of its kernel (kernel-source.tar.gz)"
    local sum
    sum="$(sha256 "$out/$kernel")"
    if [[ -f "$kernel_source.kernel-sha256" ]]; then
        [[ "$(cat "$kernel_source.kernel-sha256")" == "$sum" ]] \
            || die "the image $version carries another $arch kernel than the images taken before it, so one kernel-source file cannot cover both; rebuild the images"
        return 0
    fi
    mkdir -p "$(dirname "$kernel_source")"
    cp "$source" "$kernel_source"
    printf '%s\n' "$sum" > "$kernel_source.kernel-sha256"
}

# This run's own image, when it is the one asked for: Android <major>, with the kernel of <arch>.
if [[ -n "$local_dir" && -f "$local_dir/image.json" ]] \
    && [[ "$(jq -r .android_major "$local_dir/image.json")" == "$major" ]] \
    && jq -e --arg kernel "$kernel" '.files | has($kernel)' "$local_dir/image.json" > /dev/null; then
    for name in image.json $(jq -r '.files | keys[]' "$local_dir/image.json"); do
        ln -f "$local_dir/$name" "$out/$name" 2>/dev/null || cp "$local_dir/$name" "$out/$name"
    done
    if [[ -f "$local_dir/image.json.sig" ]]; then
        ln -f "$local_dir/image.json.sig" "$out/" 2>/dev/null || cp "$local_dir/image.json.sig" "$out/"
    fi
    version="$(jq -r .version "$out/image.json")"
    keep_source "$version" "$local_dir/kernel-source.tar.gz"
    echo "$version"
    exit 0
fi

[[ -n "$lists" && -d "$lists" ]] || die "name the folder of the checked image lists with --lists"
list="$lists/images$suffix.json"
if [[ "$channel" == prerelease && -f "$lists/images-prerelease$suffix.json" ]]; then
    list="$lists/images-prerelease$suffix.json"
fi
[[ -f "$list" ]] || die "there is no image list for $arch ($(basename "$list")) in $lists"

# The newest by build and pre-release number (-<n>.<m>), as the service orders them.
entry="$(jq -c --argjson major "$major" '[.images[] | select(.android_major == $major)]
    | max_by([.build, ((.version | split("-")[2] // "" | split(".")[1] // "0") | tonumber? // 0)]) // empty' "$list")"
[[ -n "$entry" ]] || die "$(basename "$list") names no image of Android $major"
version="$(jq -r .version <<<"$entry")"
jq -e --arg kernel "$kernel" '[.files[].name] | index($kernel)' <<<"$entry" > /dev/null \
    || die "the image $version on $(basename "$list") has no $kernel, so it is not an $arch image"

while IFS=$'\t' read -r name url size sha; do
    [[ "$name" =~ ^[A-Za-z0-9._-]+$ ]] || die "the list names a file $name, which is no plain file name"
    curl -fsSL --retry 5 --retry-all-errors -o "$out/$name" "$url"
    actual_size="$(stat -c %s "$out/$name" 2>/dev/null || stat -f %z "$out/$name")"
    [[ "$actual_size" == "$size" ]] || die "$name of $version is $actual_size bytes, and the list says $size"
    [[ "$(sha256 "$out/$name")" == "$sha" ]] || die "$name of $version does not have the SHA-256 the list gives"
done < <(jq -r '.files[] | [.name, .url, (.size | tostring), .sha256] | @tsv' <<<"$entry")
[[ -f "$out/image.json" ]] || die "the image $version has no image.json on the list"

# The kernel's source, published beside the image in the same release as the kernel build made
# it.
if [[ -n "$kernel_source" ]]; then
    kernel_url="$(jq -r --arg kernel "$kernel" '.files[] | select(.name == $kernel) | .url' <<<"$entry")"
    source_file="$(mktemp "${TMPDIR:-/tmp}/kernel-source.XXXXXX")"
    trap 'rm -f "$source_file"' EXIT
    curl -fsSL --retry 5 --retry-all-errors -o "$source_file" "${kernel_url%/*}/kernel-source.tar.gz" \
        || die "the release of the image $version has no kernel-source.tar.gz beside its $kernel"
    keep_source "$version" "$source_file"
fi
echo "$version"
