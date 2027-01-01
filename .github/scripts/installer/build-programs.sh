#!/usr/bin/env bash
# Builds the host's programs of a DSL package for this Linux or macOS computer, or those of a DSG
# package for this Linux one, and puts them in a folder of their own.
#
#   build-programs.sh <version> <folder> [<dsl-process or dsg-process> [dsl|dsg]]
#
# The program of a guest's process is built too, unless it is named: on a Linux too old for it
# (build-guest-process.sh) it comes from a newer one.
set -euo pipefail

usage="usage: build-programs.sh <version> <folder> [<dsl-process or dsg-process> [dsl|dsg]]"
version="${1:?$usage}"
folder="$(mkdir -p "${2:?$usage}" && cd "$2" && pwd)"
subsystem="${4:-dsl}"
root="$(cd "$(dirname "$0")/../../.." && pwd)"

if [[ -n "${3:-}" ]]; then
    install -m 0755 "$3" "$folder/$subsystem-process"
else
    bash "$root/.github/scripts/installer/build-guest-process.sh" "$version" "$folder/$subsystem-process" "$subsystem"
fi
cd "$root/subsystems/$subsystem"
case "$subsystem" in
    dsl)
        export DSL_VERSION="$version"
        cargo build --release -p dsl-host-core --bins
        cargo build --release -p dsl-host-kernel --bin dsl-kernel
        cp target/release/{dsl,dsl-hostd,dsl-open,dsl-kernel} "$folder"
        if [[ "$(uname)" = Linux ]]; then
            (cd "$root/dsx" && cargo build --release -p dsx-process --bin dsx-process-guard)
            cp "$root/dsx/target/release/dsx-process-guard" "$folder"
        fi
        ;;
    dsg)
        export DSG_VERSION="$version"
        cargo build --release --locked -p dsg-host-kernel --bin dsg-kernel
        cp target/release/dsg-kernel "$folder"
        ;;
    *) echo "$usage" >&2; exit 2 ;;
esac
