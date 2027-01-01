#!/usr/bin/env bash
# The lists of releases that `dsl update` reads: one for each channel and kind of setup file, signed
# with the project's key. The core writes and signs them (dsx-release, in dsx/api), so they have
# one format. They are on the release "dsl-updates", which holds nothing else, under
#
#   program-<stable|prerelease>-<kind>.json and .json.sig
#
# where <kind> is windows-x64, windows-arm64, linux-x64-deb, linux-x64-rpm, linux-arm64-deb,
# linux-arm64-rpm or macos-arm64, as DSL asks for them.
#
#   program-lists.sh keys <dsx-release>
#       says which key the builds of this release trust, and where its lists are, as the step's
#       outputs `keys` and `lists`. Without the secret both are empty, and it says so: such a release
#       has no list, and what it builds does not update itself.
#   program-lists.sh write <dsx-release> <version> <stable|prerelease> <release folder> <lists folder>
#       writes and signs the list of each DSL setup file of <release folder>. Without the secret it
#       fails.
#   program-lists.sh publish <lists folder>
#       puts the lists on the release "dsl-updates". A list that names a higher version than the
#       new one is kept.
#
# DSX_RELEASE_SIGNING_KEY is the key, 32 bytes in hexadecimal (`openssl rand -hex 32` makes one), in
# the repository secret of that name. It is read by dsx-release from the environment alone.
set -euo pipefail

die() {
    echo "program-lists.sh: $*" >&2
    exit 1
}

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
tag=dsl-updates
address="https://github.com/$(bash "$here/official-repository.sh")/releases/download"

usage="usage: program-lists.sh keys <dsx-release> | write <dsx-release> <version> <stable|prerelease> <release folder> <lists folder> | publish <lists folder>"

# The version a list names.
version_of() {
    sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([0-9.]*\)".*/\1/p' "$1" | head -n 1
}

keys() {
    local public=""
    if [[ -z "${DSX_RELEASE_SIGNING_KEY:-}" ]]; then
        echo "::warning title=This release does not update itself::The repository has no DSX_RELEASE_SIGNING_KEY secret. No list of releases is published, and \`dsl update\` of this release says that it does not update itself."
    else
        public="$("$1" public-key)"
    fi
    {
        echo "keys=$public"
        echo "lists=${public:+$address/$tag/}"
    } >> "${GITHUB_OUTPUT:?}"
}

write() {
    local tool="$1" version="$2" channel="$3" from="$4" into="$5"
    [[ "$channel" == stable || "$channel" == prerelease ]] || die "the channel is stable or prerelease, not $channel"
    [[ -n "${DSX_RELEASE_SIGNING_KEY:-}" ]] \
        || die "DSX_RELEASE_SIGNING_KEY is not set: no list of releases is written without the key that signs it"
    # The builds were given the public half before; lists of another key would be refused by all.
    if [[ -n "${DSL_UPDATE_KEYS:-}" ]]; then
        [[ "$("$tool" public-key)" == "$DSL_UPDATE_KEYS" ]] || die "the key is not the one that the builds of this release trust"
    fi
    local names name kind written=0
    names="$(bash "$here/assets.sh" names --version "$version")"
    mkdir -p "$into"
    while read -r name; do
        case "$name" in
            "DSL-v$version-win-"*-setup.exe) kind="${name#"DSL-v$version-win-"}" kind="windows-${kind%-setup.exe}" ;;
            "DSL-v$version-linux-"*.deb | "DSL-v$version-linux-"*.rpm) kind="${name#"DSL-v$version-"}" kind="${kind%.*}-${name##*.}" ;;
            "DSL-v$version-macos-"*.pkg) kind="${name#"DSL-v$version-"}" kind="${kind%.pkg}" ;;
            *) continue ;;
        esac
        [[ -s "$from/$name" ]] || die "$from has no $name"
        "$tool" list "$version" "$address/v$version/$name" "$from/$name" "$into/program-$channel-$kind.json"
        written=$((written + 1))
    done <<< "$names"
    (( written > 0 )) || die "the release has no setup file of DSL"
    echo "program-lists.sh: $written lists of DSL $version on the $channel channel"
}

publish() {
    local from="$1" list name published there out
    bash "$here/official-repository.sh" --require
    if ! gh release view "$tag" > /dev/null 2>&1; then
        # A pre-release is never shown as the latest release.
        gh release create "$tag" --prerelease --target "${GITHUB_SHA:?}" --title "DSL update lists" \
            --notes "The signed lists that \`dsl update\` reads. The releases themselves are the v<version> ones."
    fi
    there="$(gh release view "$tag" --json assets --jq '.assets[].name')"
    out="$(mktemp -d)"
    for list in "$from"/program-*.json; do
        [[ -f "$list" && -f "$list.sig" ]] || die "$from has a list without its signature, or no list"
        name="$(basename "$list")"
        if grep -qxF "$name" <<< "$there"; then
            gh release download "$tag" --pattern "$name" --dir "$out" --clobber
            published="$(version_of "$out/$name")"
            if [[ "$published" != "$(version_of "$list")" \
                && "$(printf '%s\n%s\n' "$published" "$(version_of "$list")" | sort -V | tail -n 1)" == "$published" ]]; then
                echo "$name keeps $published, which is higher than $(version_of "$list")"
                continue
            fi
        fi
        gh release upload "$tag" "$list" "$list.sig" --clobber
        echo "published $name"
    done
    rm -rf "$out"
}

case "${1:-}:$#" in
    keys:2) keys "$2" ;;
    write:6) write "$2" "$3" "$4" "$5" "$6" ;;
    publish:2) publish "$2" ;;
    *) die "$usage" ;;
esac
