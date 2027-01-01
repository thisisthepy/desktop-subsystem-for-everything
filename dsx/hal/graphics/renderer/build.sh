#!/usr/bin/env bash
# Builds gfxstream's host renderer on Linux as one static library,
# dist/lib/libdsx_gfx_backend.a, as build.ps1 does on Windows. The renderer program links it
# (dsx/hal/graphics/renderer/sys) to run the guest's Vulkan on the host GPU;
# dist/lib/dsx_gfx_backend.link names the system libraries it needs.
#
# Usage: build.sh [scratch dir] [out dir] [config] [--test-library]
#
# --test-library also builds the shared library the renderer's own tests load
# (dist/test/libgfxstream_backend.so), and those that need none (dsx_*_test).
# Nothing ships them.
set -euo pipefail

test_library=0
args=()
for arg in "$@"; do
    case "$arg" in
        --test-library) test_library=1 ;;
        *) args+=("$arg") ;;
    esac
done
set -- ${args[@]+"${args[@]}"}

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../../../.." && pwd)"
scratch="${1:-$root/.scratch}"
mkdir -p "$scratch"
scratch="$(cd "$scratch" && pwd)"
out="${2:-$scratch/build-host-gfxstream}"
config="${3:-Release}"

if [[ ! -f "$scratch/gfxstream/CMakeLists.txt" || ! -f "$scratch/aemu/CMakeLists.txt" ||
      ! -d "$scratch/angle/include" ]]; then
    bash "$here/fetch.sh" "$scratch"
fi

generator=()
if command -v ninja >/dev/null; then
    generator=(-G Ninja)
fi

cmake -B "$out" -S "$here" "${generator[@]}" \
    -DCMAKE_BUILD_TYPE="$config" \
    -DSCRATCH_DIR="$scratch" \
    -DDIST_DIR="$out/dist"
cmake --build "$out" --config "$config" --target dist_host_gfxstream
if [[ "$test_library" == 1 ]]; then
    cmake --build "$out" --config "$config" --target dist_host_gfxstream_test_library
    [[ -f "$out/dist/test/libgfxstream_backend.so" ]] || {
        echo "the build finished but the test library libgfxstream_backend.so was not made" >&2
        exit 1
    }
fi

library="$out/dist/lib/libdsx_gfx_backend.a"
for made in "$library" "$out/dist/lib/dsx_gfx_backend.link"; do
    [[ -f "$made" ]] || { echo "the build finished but $made was not made" >&2; exit 1; }
done
echo "Built host graphics renderer: $library ($(du -h "$library" | cut -f1))"
