#!/usr/bin/env bash
# Builds dsl-process, the host's program of each process of a distribution, for this Linux or
# macOS computer, or dsg-process, which is the same for DSG.
#
#   build-guest-process.sh <version> <file to write> [dsl|dsg]
#
# On Linux the C library is inside it, so it runs on any Linux wherever it is built. That library
# has to be glibc 2.36 or newer. The program moves itself into the few addresses that a
# distribution's process leaves it and starts there again, where the kernel cannot extend its data
# (brk). Before 2.36 glibc takes the memory of the first thread there without looking whether it
# got any, and the program ends with SIGSEGV; since then it takes it with mmap instead.
#
# On Linux the folder glibc beside the file tells of that library, for the package's notices
# (notices.py): "source", the source package it was made from with its version, and "copyright",
# the notices that package has.
set -euo pipefail

usage="usage: build-guest-process.sh <version> <file> [dsl|dsg]"
version="${1:?$usage}"
file="${2:?$usage}"
subsystem="${3:-dsl}"
case "$subsystem" in
    dsl) export DSL_VERSION="$version" ;;
    dsg) export DSG_VERSION="$version" ;;
    *) echo "$usage" >&2; exit 2 ;;
esac
mkdir -p "$(dirname "$file")"
file="$(cd "$(dirname "$file")" && pwd)/$(basename "$file")"

cd "$(dirname "$0")/../../../subsystems/$subsystem"
static=()
[[ "$(uname)" != Linux ]] || static=(-- -C target-feature=+crt-static)
cargo rustc --release -p "$subsystem-host-kernel" --bin "$subsystem-process" ${static[@]+"${static[@]}"}
built="target/release/$subsystem-process"
if [[ "$(uname)" = Linux ]]; then
    library="$(grep -aoE 'GNU C Library [^,]* version [0-9]+\.[0-9]+' "$built" | head -n 1 | grep -oE '[0-9]+\.[0-9]+$' || true)"
    if [[ -z "$library" || "$(printf '%s\n' 2.36 "$library" | sort -V | head -n 1)" != 2.36 ]]; then
        echo "build-guest-process.sh: $subsystem-process has the C library ${library:-of no known version} inside it, and starts only with glibc 2.36 or newer: build it on a newer Linux" >&2
        exit 1
    fi
    told="$(dirname "$file")/glibc"
    mkdir -p "$told"
    dpkg-query -W -f '${source:Package} ${source:Version}\n' libc6-dev > "$told/source"
    cp /usr/share/doc/libc6-dev/copyright "$told/copyright"
fi
cp "$built" "$file"
