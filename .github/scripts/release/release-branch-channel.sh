#!/usr/bin/env bash
# Usage: ./.github/scripts/release/release-branch-channel.sh <ref> [<version> <requested channel>]
#
# Decides what a release workflow may publish from the ref it runs on ($GITHUB_REF).
#
#   refs/heads/release   a reviewed release: below 1.0 a pre-release, from 1.0 stable or
#                        pre-release as chosen (release-channel.sh decides that part).
#   refs/heads/preview   a pre-release or a Development build: always a pre-release;
#                        choosing stable fails.
#   anything else        main, develop, another branch, a tag or a pull request ref: fails,
#                        so nothing is built or published from them.
#
# With only <ref> it checks the branch and prints its name (release or preview), for a
# workflow that publishes nothing on a channel. With <version> and <requested channel> it
# prints the channel the installer release of <version> goes on: stable or prerelease.
#
# Binaries come from the same code as the published source, and only reviewed code becomes
# stable. preview is where the next release is prepared, made from develop and merged back
# into it. release is rebuilt from preview by the release sync and reviewed through its pull
# request into main. main only shows the published code, and develop carries work for a
# later release, so neither publishes anything.

set -euo pipefail

die() {
    echo "release-branch-channel: $*" >&2
    exit 1
}

[[ $# -eq 1 || $# -eq 3 ]] \
    || die "usage: release-branch-channel.sh <ref> [<version> <stable|prerelease>]"
ref="$1"

case "$ref" in
    refs/heads/release) branch=release ;;
    refs/heads/preview) branch=preview ;;
    refs/heads/main)
        die "this run is on the branch main, which only shows the published code; reviewed releases are published from release and pre-releases from preview"
        ;;
    refs/heads/develop)
        die "this run is on the branch develop, which carries work for a later release; pre-releases are published from preview and reviewed releases from release"
        ;;
    refs/tags/*)
        die "this run is on the tag ${ref#refs/tags/}; releases are published only from release or preview, so run the workflow on one of those branches"
        ;;
    refs/heads/*)
        die "this run is on the branch ${ref#refs/heads/}; releases are published only from release (reviewed releases) or preview (pre-releases), so nothing is published from it"
        ;;
    *)
        die "this run is on $ref, which is not a branch; releases are published only from release or preview"
        ;;
esac

if [[ $# -eq 1 ]]; then
    echo "$branch"
    exit 0
fi

version="$2"
requested="$3"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if [[ "$branch" == preview ]]; then
    if [[ "$requested" == stable ]]; then
        die "preview publishes pre-releases only; release $version from release to publish it on the stable channel, or choose prerelease"
    fi
    # The version and the channel name are still checked.
    bash "$here/release-channel.sh" "$version" "$requested" >/dev/null
    echo prerelease
else
    bash "$here/release-channel.sh" "$version" "$requested"
fi
