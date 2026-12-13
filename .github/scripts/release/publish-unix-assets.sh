#!/usr/bin/env bash
# Usage: ./.github/scripts/release/publish-unix-assets.sh --version <v> --preset-majors <majors>
#                                                        --newest-major <n> --repo-key yes|no <folder>
#
# Adds the macOS and Linux files in <folder> to the release v<v>, which the Windows installer
# job published: each file as an asset, its SHA-256 in the release's SHA256SUMS.txt, and the
# notes' section about them (unix-release-notes.sh) before the trademark line. It runs after the
# ARM64 installer job, which edits the same SHA256SUMS.txt and notes, so neither loses the
# other's lines. Publishing again replaces this job's files, lines and section. With
# kernel-source-arm64.tar.gz in <folder>, the source of the arm64 kernel those files carry, it
# adds that too (publish-kernel-source.sh).
#
# Every file must have a name unix-assets.sh gives for this version and these preset majors; a
# folder holding any other is refused before anything is published. Which of them are present is
# for the caller to check afterwards (unix-assets.sh check), so the files of a platform whose
# build passed are published even when the other's failed. Needs gh with GH_TOKEN and GH_REPO.

set -euo pipefail

die() {
    echo "publish-unix-assets: $*" >&2
    exit 1
}

version=""
majors=""
newest=""
repo_key=""
dir=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --version) version="$2"; shift 2 ;;
        --preset-majors) majors="$2"; shift 2 ;;
        --newest-major) newest="$2"; shift 2 ;;
        --repo-key) repo_key="$2"; shift 2 ;;
        -*) die "unknown argument $1" ;;
        *) dir="$1"; shift ;;
    esac
done
[[ -n "$dir" && -d "$dir" ]] || die "name the folder of the packages"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
dir="$(cd "$dir" && pwd)"

expected="$(bash "$here/unix-assets.sh" names --version "$version" --macos "$majors" --linux "x64 arm64")"
shopt -s nullglob
files=()
for file in "$dir"/*.pkg "$dir"/*.dmg "$dir"/*.deb "$dir"/*.rpm; do
    grep -qxF "$(basename "$file")" <<<"$expected" \
        || die "$(basename "$file") is not a name the release gives its files"
    files+=("$file")
done
[[ ${#files[@]} -gt 0 ]] || die "$dir holds no macOS or Linux file to publish"

tag="v$version"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# SHA256SUMS.txt: the lines the Windows jobs wrote, without any this job wrote before, and one
# line for each file here.
gh release download "$tag" --pattern SHA256SUMS.txt --dir "$work" \
    || die "the release $tag has no SHA256SUMS.txt"
sums="$work/SHA256SUMS.txt"
for file in "${files[@]}"; do
    name="$(basename "$file")"
    grep -v "  $name\$" "$sums" > "$sums.new" || true
    mv "$sums.new" "$sums"
    hash="$(sha256sum "$file" | cut -d' ' -f1)"
    printf '%s  %s\n' "$hash" "$name" >> "$sums"
done
gh release upload "$tag" "${files[@]}" "$sums" --clobber

# The notes: the section before "Android is a trademark of Google LLC.", which the Windows notes
# end their own part with, and an earlier copy of the section taken out first.
bash "$here/unix-release-notes.sh" --version "$version" --newest-major "$newest" \
    --repo-key "$repo_key" "$dir" > "$work/section.md"
gh release view "$tag" --json body --jq .body > "$work/body.md"
awk -v section="$work/section.md" '
    BEGIN { while ((getline line < section) > 0) text = text line "\n" }
    { sub(/\r$/, "") }
    /^<!-- dsa-macos-linux:start -->$/ { skip = 1 }
    skip { if ($0 ~ /^<!-- dsa-macos-linux:end -->$/) skip = 0; next }
    !placed && $0 == "Android is a trademark of Google LLC." { printf "%s\n", text; placed = 1 }
    { print }
    END { if (!placed) printf "\n%s", text }
' "$work/body.md" > "$work/notes.md"
gh release edit "$tag" --notes-file "$work/notes.md"
echo "added ${#files[@]} macOS and Linux files to $tag"

# The source of the arm64 kernel the macOS and ARM64 Linux packages carry, which the ARM64
# Windows installer job may have published already; that one must be the same.
if [[ -f "$dir/kernel-source-arm64.tar.gz" ]]; then
    bash "$here/publish-kernel-source.sh" --version "$version" --arch arm64 "$dir/kernel-source-arm64.tar.gz"
fi
