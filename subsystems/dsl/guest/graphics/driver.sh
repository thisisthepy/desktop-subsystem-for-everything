#!/usr/bin/env bash
# Makes the Vulkan driver of the guest, which has the host's renderer draw:
#
#   driver.sh <x86_64|arm64> <empty folder>
#
# It goes into the folder `graphics` beside dsl-hostd, which shows it to the guest where the host has
# a renderer. It is not in the first files, which every host has in memory.
#
# It is Mesa's gfxstream driver, at the revision patches/mesa/README.md names, with the patches of
# patches/mesa and of patches/gfxstream that are the guest's, and what hosted/ has. A program loads
# it into its own process, so it is linked with the C library of the distributions, and is built on
# Linux on the processor it is for, on nothing newer than the oldest distribution DSL offers.
# Beside that it takes libwayland-client from the distribution, as an app that has a window does.
#
# It needs a C++ compiler, ninja, uv, wayland-scanner, and the headers of Wayland, its protocols
# and XCB.
set -euo pipefail

processor="${1:?usage: driver.sh <x86_64|arm64> <empty folder>}"
folder="${2:?usage: driver.sh <x86_64|arm64> <empty folder>}"
case "$processor" in
    x86_64) machine=x86_64 ;;
    arm64) machine=aarch64 ;;
    *)
        echo "the processor is x86_64 or arm64, not $processor" >&2
        exit 2
        ;;
esac
if [[ "$(uname -s)" != Linux || "$(uname -m)" != "$machine" ]]; then
    echo "the graphics driver is built on Linux on $machine" >&2
    exit 1
fi
mkdir -p "$folder"
folder="$(cd "$folder" && pwd)"
# The C library of the oldest distribution DSL offers, Ubuntu 24.04.
oldest=2.39
# What is built here takes the newest functions this computer's libraries have, the C library's and
# Wayland's, so a newer computer is said to be wrong now and not after the build.
here="$(getconf GNU_LIBC_VERSION | cut -d' ' -f2)"
if [ "$(printf '%s\n' "$here" "$oldest" | sort -V | tail -n 1)" != "$oldest" ]; then
    echo "the graphics driver is built where the oldest distribution's glibc $oldest is, not $here" >&2
    exit 1
fi
own="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$own/../../../.." && pwd)"
scratch="${DSL_GRAPHICS_SCRATCH:-$root/.scratch/dsl-graphics}"
mkdir -p "$scratch"

mesa_revision=224e91e39836d3ca31f80df2e0379e55c70574f8
gfxstream_revision=d047a57228332d995d36600792fa9ccc26cf8ae6

# The one commit alone: no build reads the history.
checkout() {
    local remote="$1" dir="$2" revision="$3"
    if [[ ! -d "$dir/.git" ]]; then
        git init -q "$dir"
        git -C "$dir" remote add origin "$remote"
    fi
    git -C "$dir" cat-file -e "$revision^{commit}" 2>/dev/null ||
        git -C "$dir" fetch -q --depth 1 --no-tags origin "$revision"
    git -C "$dir" checkout -q --force --detach "$revision"
    git -C "$dir" clean -fdxq
}

patch_with() {
    local dir="$1" patch
    shift
    for patch in "$@"; do
        [[ -e "$patch" ]] || { echo "no such patch: $patch" >&2; exit 1; }
        git -C "$dir" apply --recount "$patch"
    done
}

mesa="$scratch/mesa3d"
gfxstream="$scratch/gfxstream"
checkout https://android.googlesource.com/platform/external/mesa3d "$mesa" "$mesa_revision"
checkout https://android.googlesource.com/platform/hardware/google/gfxstream "$gfxstream" "$gfxstream_revision"
patch_with "$mesa" "$root"/patches/mesa/0002-*.patch "$root"/patches/mesa/0003-*.patch \
    "$root"/patches/mesa/0008-*.patch "$root"/patches/mesa/guest/*.patch "$root"/patches/mesa/linux/*.patch
patch_with "$gfxstream" "$root"/patches/gfxstream/0001-*.patch "$root"/patches/gfxstream/guest/*.patch \
    "$root"/patches/gfxstream/linux/*.patch

# What is not Mesa's goes beside its own files.
hosted="$mesa/src/gfxstream/guest/hosted"
cp -r "$own/hosted" "$hosted"
cp "$own/dsl-x11-window-v1.xml" "$hosted/"
cp -r "$root/dsx/hal/graphics/include" "$hosted/dsx"
guest="$gfxstream/guest"
mkdir -p "$hosted/gfxstream/include/aemu/base"
cp "$guest"/renderControl_enc/*.{h,cpp} "$guest"/OpenglSystemCommon/HvSocketStream.{h,cpp} \
    "$guest"/OpenglCodecCommon/{ChecksumCalculator.cpp,EncoderDebug.h,glUtils.{h,cpp},gl_base_types.h} \
    "$guest"/android-emu/aemu/base/{Process,Tracing}.cpp "$hosted/gfxstream/"
cp -r "$guest"/OpenglCodecCommon/include/. "$hosted/gfxstream/include/"
cp "$guest"/android-emu/aemu/base/{Process,Tracing}.h "$hosted/gfxstream/include/aemu/base/"

# This Mesa names no libdrm to build, and the driver is to need none of the distribution's.
cat > "$mesa/subprojects/libdrm.wrap" <<'WRAP'
[wrap-git]
url = https://gitlab.freedesktop.org/mesa/drm.git
revision = libdrm-2.4.124
depth = 1
WRAP

venv="$scratch/venv"
[[ -d "$venv" ]] || uv venv -q "$venv"
uv pip install -q --python "$venv/bin/python" meson==1.8.2 ninja mako pyyaml packaging
export PATH="$venv/bin:$PATH"

build="$scratch/build-$processor"
rm -rf "$build"
meson setup "$build" "$mesa" --buildtype=release \
    -Dcpp_link_args="-static-libstdc++ -static-libgcc" \
    --force-fallback-for=libdrm -Dlibdrm:default_library=static \
    -Dlibdrm:intel=disabled -Dlibdrm:radeon=disabled -Dlibdrm:amdgpu=disabled \
    -Dlibdrm:nouveau=disabled -Dlibdrm:vmwgfx=disabled -Dlibdrm:tests=false \
    -Dlibdrm:man-pages=disabled -Dlibdrm:valgrind=disabled -Dlibdrm:cairo-tests=disabled \
    -Dplatforms=wayland -Dgallium-drivers= -Dvulkan-drivers=gfxstream -Dvulkan-layers= \
    -Dllvm=disabled -Dgbm=disabled -Degl=disabled -Dopengl=false -Dglx=disabled \
    -Dgles1=disabled -Dgles2=disabled -Dzstd=disabled -Dshader-cache=disabled \
    -Dxmlconfig=disabled -Dexpat=disabled -Dvalgrind=disabled -Dlibunwind=disabled \
    -Dbuild-tests=false
# In CI one run shows the errors of every file, not only those of the first that fails.
ninja -C "$build" ${CI:+-k 0} src/gfxstream/guest/vulkan/libvulkan_gfxstream.so

library="$folder/libvulkan_dsl.so"
install -m 755 "$build/src/gfxstream/guest/vulkan/libvulkan_gfxstream.so" "$library"
strip --strip-unneeded "$library"

asked="$(grep -aoE 'GLIBC_2\.[0-9]+' "$library" | sed 's/GLIBC_//' | sort -uV | tail -n 1)"
if [ "$(printf '%s\n' "$asked" "$oldest" | sort -V | tail -n 1)" != "$oldest" ]; then
    echo "the graphics driver needs glibc $asked, and a distribution has $oldest" >&2
    exit 1
fi
# An app that has no window finds the driver too, so it asks for nothing else a distribution may lack.
needed="$(objdump -p "$library" | awk '$1 == "NEEDED" { print $2 }')"
for name in $needed; do
    case "$name" in
        libc.so.6 | libm.so.6 | libdl.so.2 | libpthread.so.0 | librt.so.1 | ld-linux-*) ;;
        libwayland-client.so.0 | libudev.so.1 | libz.so.1) ;;
        *)
            echo "the graphics driver needs $name, which a distribution may not have" >&2
            exit 1
            ;;
    esac
done
echo "$library: $(stat -c %s "$library") bytes, needs $(echo $needed)"
