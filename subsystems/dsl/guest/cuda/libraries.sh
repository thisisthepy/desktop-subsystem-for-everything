#!/usr/bin/env bash
# Makes the libraries that programs of the guest find CUDA and NVML by on a Windows host:
#
#   libraries.sh <x86_64|arm64> <empty folder>
#
# They go into the folder `cuda` beside dsl-hostd, which shows it to the guest where the host has
# NVIDIA's driver. They are not in the first files, which every host has in memory.
#
# A program loads them into its own process, so they are linked with the C library of the
# distributions. Where the compiler's own is newer than the oldest distribution's, a library
# could ask for more than is there: that is looked at here, and is an error.
set -euo pipefail

processor="${1:?usage: libraries.sh <x86_64|arm64> <empty folder>}"
folder="${2:?usage: libraries.sh <x86_64|arm64> <empty folder>}"
mkdir -p "$folder"
case "$processor" in
    x86_64) target=x86_64-unknown-linux-gnu ;;
    arm64) target=aarch64-unknown-linux-gnu ;;
    *)
        echo "the processor is x86_64 or arm64, not $processor" >&2
        exit 2
        ;;
esac
# The C library of the oldest system they are loaded in: not a distribution of DSL's but an image of a
# container, which they are shown to as they are. Those that programs of CUDA are published as are made of
# Ubuntu 22.04 and Debian 12, whose is newer, and of Red Hat's 9.
oldest=2.34
workspace="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

CARGO_PROFILE_RELEASE_STRIP=symbols \
    cargo build --quiet --release --manifest-path "$workspace/Cargo.toml" --target "$target" \
    -p dsl-guest-cuda -p dsl-guest-nvml -p dsl-guest-cuda-manager \
    -p dsl-guest-cuda-services
built="${CARGO_TARGET_DIR:-$workspace/target}/$target/release"
cp "$built/libcuda.so" "$folder/libcuda.so.1"
cp "$built/libnvidia_ml.so" "$folder/libnvidia-ml.so.1"
# What a container finds as `nvidia-smi`.
cp "$built/dsl-gpu" "$folder/dsl-gpu"
# What finds the services of a distribution that come with a runtime of their own.
cp "$built/dsl-cuda-services" "$folder/dsl-cuda-services"

# The libraries that stand on libcuda.so.1. Programs ask for their functions by the version NVIDIA's
# have them in, which is the library's name, and cargo makes no library with versions. Each finds
# libcuda.so.1 as any library of CUDA does.
CARGO_PROFILE_RELEASE_STRIP=debuginfo \
    cargo build --quiet --release --manifest-path "$workspace/Cargo.toml" --target "$target" \
    -p dsl-guest-cuda-runtime -p dsl-guest-cuda-blas -p dsl-guest-cuda-dnn \
    -p dsl-guest-cuda-math
versions="$(mktemp)"
# joined <name> <what cargo made> <its functions>
joined() {
    echo "$1 { global: $3 local: *; };" > "$versions"
    "${CC:-cc}" -shared -nodefaultlibs -o "$folder/$1" "-Wl,-soname,$1" \
        "-Wl,--version-script=$versions" -Wl,--gc-sections -Wl,-z,defs -Wl,--strip-all \
        -Wl,--whole-archive "$built/$2" -Wl,--no-whole-archive \
        "$folder/libcuda.so.1" -lgcc_s -lm -lc -lgcc
}
joined libcudart.so.12 libcudart.a 'cuda*; __cuda*;'
# One is a part of the other for this subsystem, and two libraries for programs.
joined libcublas.so.12 libcublas.a 'cublas[!L]*; cublasLogger*;'
joined libcublasLt.so.12 libcublas.a 'cublasLt*;'
joined libcudnn.so.9 libcudnn.a 'cudnn*;'
joined libcufft.so.11 libcumath.a 'cufft*;'
joined libcusparse.so.12 libcumath.a 'cusparse*;'
joined libcusolver.so.11 libcumath.a 'cusolver*;'
# Those of programs made with CUDA 13. cuDNN's and cuSPARSE's have the same names in both. Only the
# runtime has functions that are others under a name they had before.
joined libcublas.so.13 libcublas.a 'cublas[!L]*; cublasLogger*;'
joined libcublasLt.so.13 libcublas.a 'cublasLt*;'
joined libcufft.so.12 libcumath.a 'cufft*;'
joined libcusolver.so.12 libcumath.a 'cusolver*;'
CARGO_PROFILE_RELEASE_STRIP=debuginfo \
    cargo build --quiet --release --manifest-path "$workspace/Cargo.toml" --target "$target" \
    -p dsl-guest-cuda-runtime --features cuda13
joined libcudart.so.13 libcudart.a 'cuda*; __cuda*;'
rm "$versions"

# What a program's loader asks. It is opened for every program, so it is two pieces that need nothing
# put right, and no library. What has a program in a container start with it is as small.
# small <name> <its source> <its functions>
small() {
    object="$(mktemp)"
    rustc --edition 2021 --target "$target" --crate-type lib --crate-name dsl_small -C panic=abort \
        -C opt-level=2 -C relocation-model=pic --emit "obj=$object" \
        "$workspace/guest/cuda/audit/src/$2"
    versions="$(mktemp)"
    echo "{ $3 local: *; };" > "$versions"
    "${CC:-cc}" -shared -nostdlib -o "$folder/$1" "-Wl,--version-script=$versions" \
        -Wl,-z,defs -Wl,-z,noseparate-code -Wl,-z,norelro -Wl,-z,noexecstack -Wl,--hash-style=gnu \
        -Wl,--build-id=none -Wl,--gc-sections -Wl,--strip-all "$object"
    rm "$object" "$versions"
}
small dsl-audit.so lib.rs 'global: la_version; la_objsearch;'
small dsl-again.so again.rs ''
for library in "$folder"/*; do
    # One of them needs no C library at all, which is no error.
    asked="$({ grep -aoE 'GLIBC_2\.[0-9]+' "$library" || true; } | sed 's/GLIBC_//' | sort -uV | tail -n 1)"
    # No container has this one, and what it asks for of a newer one it can be without.
    most="$oldest"
    [ "$(basename "$library")" != dsl-cuda-services ] || most=2.39
    if [ "$(printf '%s\n' "$asked" "$most" | sort -V | tail -n 1)" != "$most" ]; then
        echo "$(basename "$library") needs glibc $asked, and there may be only $most" >&2
        exit 1
    fi
done
