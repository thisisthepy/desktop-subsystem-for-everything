#!/bin/sh
# Builds the X server into /made, in the container that server.sh starts:
#
#   make.sh <x86_64|aarch64> <user>:<group>
set -eu

machine="$1"
owner="$2"
version=24.1.15
sum=7311b4bcda22cfc19cb99680eb1c35cfc1ea885981310639f0429fe2948c122e
# Where a distribution has the folder (X_SERVER_FOLDER of protocol/base).
place=/run/dsl/parts/x11/x-server

apk update --quiet
apk add --quiet --no-progress build-base meson pkgconf patchelf \
    wayland-dev wayland-protocols libxcvt-dev libxfont2-dev libxkbfile-dev libx11-dev libxau-dev \
    libmd-dev libdrm-dev libxshmfence-dev pixman-dev xorgproto xtrans xkbcomp xkeyboard-config

work=/work
mkdir -p "$work/gl" "$work/mesa"
cd "$work"
wget -q "https://xorg.freedesktop.org/releases/individual/xserver/xwayland-$version.tar.xz"
echo "$sum  xwayland-$version.tar.xz" | sha256sum -c
tar xJf "xwayland-$version.tar.xz"

# --- What an app that draws with OpenGL asks the server for is which formats it has. Mesa's own answer
# for X servers is a small file (dril), which is taken without the rest of Mesa.
for package in mesa-dev mesa-dri-gallium; do
    apk fetch --quiet --stdout "$package" > "$work/$package.apk"
    tar xzf "$work/$package.apk" -C "$work/mesa"
done
for file in include/GL/gl.h include/GL/internal/dri_interface.h lib/dri/swrast_dri.so; do
    [ -e "$work/mesa/usr/$file" ] || { echo "Mesa's packages have no $file any more" >&2; exit 1; }
done
cat > "$work/gl/dri.pc" <<PC
dridriverdir=$place/dri
Name: dri
Description: Mesa's interface for X servers
Version: 1
Cflags: -I$work/mesa/usr/include
PC
cat > "$work/gl/gl.pc" <<PC
Name: gl
Description: stands for OpenGL, which only an app that has the server draw would call
Version: 1.2
Cflags: -I$work/mesa/usr/include
Libs: $work/gl/libGL.a
PC
# It is filled below, once it is known what is called.
ar rcs "$work/gl/libGL.a"

export PKG_CONFIG_PATH="$work/gl"
fonts=/usr/share/fonts/X11
meson setup "$work/build" "$work/xwayland-$version" --prefix=/usr --buildtype=release \
    -Dglamor=false -Ddri3=false -Dglx=true -Dxvfb=false -Dxwayland_ei=false -Dlibdecor=false \
    -Dsecure-rpc=false -Dxdmcp=false -Dxdm-auth-1=false -Dxselinux=false -Dsystemd_notify=false \
    -Dlibunwind=false -Dsha1=libmd -Ddocs=false -Ddevel-docs=false -Dlisten_tcp=false \
    -Dxkb_dir="$place/xkb" -Dxkb_bin_dir="$place" -Dxkb_output_dir="$place/compiled" \
    -Ddefault_font_path="$fonts/misc,$fonts/100dpi/:unscaled,$fonts/75dpi/:unscaled,$fonts/Type1,$fonts/100dpi,$fonts/75dpi,built-ins"

# --- The server has code that draws for an app with OpenGL itself (indirect GLX), which is off unless it
# is started for that, and DSL does not. Its calls end the server, in place of a whole Mesa.
# Targets are asked for by the names that meson.build gives them: the file of a library is called otherwise.
meson compile -C "$work/build" libxserver_glx
archive="$(find "$work/build/glx" -name '*xserver_glx.a')"
[ -f "$archive" ] || { echo "the server's OpenGL is not where it was: $archive" >&2; exit 1; }
nm "$archive" | awk '$1 == "U" && $2 ~ /^gl[A-Z]/ { print $2 }' | sort -u > calls
nm "$archive" | awk '$2 == "T" && $3 ~ /^gl[A-Z]/ { print $3 }' | sort -u > own
comm -23 calls own > missing
[ -s missing ] || { echo "the server calls no OpenGL, so gl.pc is not needed any more" >&2; exit 1; }
{
    echo '#include <stdlib.h>'
    awk '{ print "void " $1 "(void) { abort(); }" }' missing
} > "$work/gl/calls.c"
cc -O2 -c -o "$work/gl/calls.o" "$work/gl/calls.c"
ar rcs "$work/gl/libGL.a" "$work/gl/calls.o"
meson compile -C "$work/build" Xwayland

# --- What goes into the folder.
made=/made
loader="ld-musl-$machine.so.1"
install -m 755 "$work/build/hw/xwayland/Xwayland" "$made/Xwayland"
install -m 755 "$(command -v xkbcomp)" "$made/xkbcomp"
strip "$made/Xwayland"
install -m 755 "/lib/$loader" "$made/$loader"
for program in Xwayland xkbcomp; do
    ldd "$made/$program"
done | awk '$2 == "=>" && $3 ~ /^\// { print $1, $3 }' | sort -u > libraries
while read -r name file; do
    case "$name" in
        # The loader is the C library.
        libc.musl-* | ld-musl-*) ;;
        # Whose licences x-server.txt has (host/packaging/licenses).
        libpixman-1.so.0 | libXfont2.so.2 | libfontenc.so.1 | libfreetype.so.6 | libz.so.1 | libbz2.so.1 | \
            libpng16.so.16 | libbrotlidec.so.1 | libbrotlicommon.so.1 | libwayland-client.so.0 | libffi.so.8 | \
            libxcvt.so.0 | libdrm.so.2 | libxshmfence.so.1 | libmd.so.0 | libbsd.so.0 | libXau.so.6 | libXdmcp.so.6 | libX11.so.6 | \
            libxcb.so.1 | libxkbfile.so.1)
            install -m 644 "$file" "$made/$name"
            ;;
        *)
            echo "the X server needs $name, whose licence x-server.txt does not have" >&2
            exit 1
            ;;
    esac
done < libraries
for program in Xwayland xkbcomp; do
    patchelf --set-interpreter "$place/$loader" --set-rpath "$place" "$made/$program"
done

# Its list of formats is loaded by the name of the driver that draws with the CPU. The part of it that
# asks a GPU's driver is never reached, as there is no library of EGL here.
mkdir -p "$made/dri"
install -m 755 "$(readlink -f "$work/mesa/usr/lib/dri/swrast_dri.so")" "$made/dri/swrast_dri.so"
printf 'void *gbm_create_device(int fd) { (void)fd; return 0; }\nvoid gbm_device_destroy(void *it) { (void)it; }\n' \
    > "$work/gl/gbm.c"
cc -O2 -shared -fPIC -Wl,-soname,libgbm.so.1 -o "$made/libgbm.so.1" "$work/gl/gbm.c"
strip "$made/libgbm.so.1"
asked="$(nm -D --undefined-only "$made/dri/swrast_dri.so" | awk '{ print $2 }' | grep '^gbm_' | sort -u | tr '\n' ' ')"
[ "$asked" = "gbm_create_device gbm_device_destroy " ] || {
    echo "Mesa's list of formats calls $asked of libgbm" >&2
    exit 1
}

# The keyboards' layouts. The lists for a desktop's settings are not read by the server.
cp -rL /usr/share/X11/xkb "$made/xkb"
rm -f "$made"/xkb/rules/*.xml "$made"/xkb/rules/*.lst "$made"/xkb/rules/*.dtd
find "$made/xkb" -name 'README*' -delete

{
    echo "Xwayland $version, built for DSL"
    echo "As Alpine Linux $(cat /etc/alpine-release) has them:"
    apk list --installed musl xkbcomp xkeyboard-config libx11 libxcb libxau libxdmcp libxkbfile libxfont2 \
        libfontenc freetype libpng zlib libbz2 brotli-libs pixman wayland-libs-client libffi libxcvt libdrm \
        libxshmfence libmd libbsd | sort
    apk list mesa-dri-gallium
} > "$made/VERSIONS"

# --- It starts from its place, as in a distribution.
mkdir -p "$(dirname "$place")"
ln -s "$made" "$place"
"$place/Xwayland" -version
chown -R "$owner" "$made"
