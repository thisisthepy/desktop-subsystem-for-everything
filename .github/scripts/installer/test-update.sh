#!/usr/bin/env bash
# The list of releases that the Installer test has DSL update itself from. Its key is made for one
# job, signs one list and is gone with it: it has nothing to do with the key of real releases. The
# list is written by the program that writes those of a release.
#
#   test-update.sh key <folder>
#       makes the key in <folder>, and gives the build of DSL what it has to know: whose lists it
#       takes, and where the computer of the test has them.
#   test-update.sh list <folder> <version> <kind> <setup file>
#       writes the list and its signature beside the setup file.
#
# A test copies the setup file and its list to where that build looks for them.
set -euo pipefail

usage="usage: test-update.sh key <folder> | list <folder> <version> <kind> <setup file>"
if [ "$RUNNER_OS" = Windows ]; then place=C:/dsl-update/; else place=/tmp/dsl-update/; fi
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
tool="$root/dsx/target/release/dsx-release"
(cd "$root/dsx" && cargo build --release -p dsx-api --bin dsx-release)

case "${1:?$usage}" in
    key)
        mkdir -p "${2:?$usage}"
        openssl rand -hex 32 > "$2/key"
        public="$(DSX_RELEASE_SIGNING_KEY="$(cat "$2/key")" "$tool" public-key)"
        {
            echo "DSL_UPDATE_KEYS=$public"
            echo "DSL_UPDATE_LISTS=$place"
        } >> "$GITHUB_ENV" ;;
    list)
        file="${5:?$usage}"
        DSX_RELEASE_SIGNING_KEY="$(cat "$2/key")" "$tool" list "$3" "$place$(basename "$file")" "$file" \
            "$(dirname "$file")/program-prerelease-$4.json"
        cat "$(dirname "$file")/program-prerelease-$4.json" ;;
    *) echo "$usage" >&2; exit 2 ;;
esac
