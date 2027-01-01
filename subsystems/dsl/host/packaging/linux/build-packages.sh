#!/usr/bin/env bash
# Makes DSL's packages for Linux, a .deb and an .rpm, from programs already built:
#
#   build-packages.sh --version <x.y.z[-dev.n]> --arch amd64|arm64 --out <folder>
#                     --programs <folder> --kernel <vmlinux> --first-files <cpio>
#                     --x-server <folder of guest/x11/server.sh> --licenses <folder of notices.py>
#                     [--settings <dsx-settings>]
#                     [--pieces <folder of the lists of system-pieces.sh>]
#
# Both install the same:
#
#   /usr/lib/dsl/bin/                 the programs, the guest's kernel and its first files
#   /usr/lib/dsl/packaging/           what the package's own scripts run
#   /usr/bin/dsl                      the command
#   /etc/apparmor.d/dsl-container     lets DSL's container make its user namespace on Ubuntu
#   /usr/share/doc/<package>/         the licences
#
# DSL has no service of the computer's and no user of its own: each user's runs as that user, with
# everything it keeps in that user's home. A removal leaves the distributions there.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=../../../../../dsx/setup/packages.linux.sh
. "$here/../../../../../dsx/setup/packages.linux.sh"
package=desktop-subsystem-for-linux
version= arch= out= programs= kernel= first_files= x_server= licenses= settings= pieces=

die() { echo "build-packages.sh: $*" >&2; exit 1; }

while [[ $# -gt 0 ]]; do
    [[ $# -ge 2 ]] || die "$1 needs a value"
    case "$1" in
        --version) version="$2" ;;
        --arch) arch="$2" ;;
        --out) out="$2" ;;
        --programs) programs="$2" ;;
        --kernel) kernel="$2" ;;
        --first-files) first_files="$2" ;;
        --x-server) x_server="$2" ;;
        --licenses) licenses="$2" ;;
        --settings) settings="$2" ;;
        --pieces) pieces="$2" ;;
        *) die "unknown option $1" ;;
    esac
    shift 2
done
is_version "$version" \
    || die "\"$version\" is neither a release's version (0.1.0) nor a development build's (0.1.0-dev.7)"
architecture "$arch"
[[ -n "$out" ]] || die "name the output folder with --out"

# --- What an installed DSL opens, by the names it opens it with.
stage="$(mkdir -p "$out" && cd "$out" && pwd)/stage"
out="$(dirname "$stage")"
rm -rf "$stage"
install -d "$stage/usr/lib/dsl/bin" "$stage/usr/lib/dsl/packaging" "$stage/usr/bin" \
    "$stage/etc/apparmor.d" "$stage/usr/share/doc/$package"
for program in dsl dsl-hostd dsl-open dsl-kernel dsl-process dsx-process-guard; do
    [[ -s "$programs/$program" ]] || die "the package would be without $program"
    install -m 0755 "$programs/$program" "$stage/usr/lib/dsl/bin/"
done
[[ -s "$kernel" ]] || die "the package would be without the guest's kernel"
[[ -s "$first_files" ]] || die "the package would be without the guest's first files"
[[ "$(od -An -tu2 -j18 -N2 "$kernel" | tr -d ' ')" = "$machine" ]] || die "$kernel is not a kernel for $arch"
install -m 0644 "$kernel" "$stage/usr/lib/dsl/bin/vmlinux"
install -m 0644 "$first_files" "$stage/usr/lib/dsl/bin/dsl-first-files.cpio"
# The X server for the distributions without one of their own.
for file in Xwayland xkbcomp xkb/rules/evdev dri/swrast_dri.so; do
    [[ -s "$x_server/$file" ]] || die "the package would be without x-server/$file"
done
cp -r "$x_server" "$stage/usr/lib/dsl/bin/x-server"
chmod -R u=rwX,go=rX "$stage/usr/lib/dsl/bin/x-server"
# The lists of the distributions that come in pieces.
[[ -z "$pieces" ]] || install -m 0644 "$pieces"/*.pieces "$stage/usr/lib/dsl/bin/"
ln -s ../lib/dsl/bin/dsl "$stage/usr/bin/dsl"
install -m 0755 "$here/give-privileges.sh" "$here/../unix/every-user.sh" \
    "$here/../unix/install-update.sh" "$stage/usr/lib/dsl/packaging/"
install -m 0644 "$here/../apparmor/dsl-container" "$stage/etc/apparmor.d/"
for text in NOTICE.txt LICENSE.txt gpl-2.0.txt lgpl-2.1.txt glibc.txt crates.txt rust-library.html guest-libraries.txt x-server.txt; do
    [[ -s "$licenses/$text" ]] || die "the package would be without $text"
    install -m 0644 "$licenses/$text" "$stage/usr/share/doc/$package/"
done
install -m 0644 "$licenses/NOTICE.txt" "$stage/usr/share/doc/$package/copyright"

# The settings app, with its entry of the menu. It needs GTK, which a computer without a desktop
# does not get for it.
settings_needs= settings_files=
if [[ -n "$settings" ]]; then
    [[ -s "$settings" ]] || die "the package would be without the settings app"
    bash "$here/settings-app.sh" "$settings" "$stage"
    settings_needs=", libgtk-4-1, libadwaita-1-0"
    settings_files="$(cd "$stage" && find usr/share/applications usr/share/icons usr/share/metainfo -type f | sed 's|^|/|')"
fi

# The C library the programs were linked with is the oldest they start with.
glibc="$(oldest_glibc "$stage"/usr/lib/dsl/bin/{dsl,dsl-hostd,dsl-open,dsl-kernel,dsx-process-guard})"

# --- What the packages do around their files.
every_user=/usr/lib/dsl/packaging/every-user.sh
read -r -d '' after_install <<'END' || true
if command -v apparmor_parser >/dev/null 2>&1 && [ -d /sys/kernel/security/apparmor ]; then
    # An AppArmor older than 4.0 cannot read the profile, and restricts no user namespace.
    apparmor_parser -r -W /etc/apparmor.d/dsl-container 2>/dev/null || true
fi
/usr/lib/dsl/packaging/give-privileges.sh
/usr/lib/dsl/packaging/every-user.sh go-on
END
# A package of before may not have the script.
before_upgrade="[ ! -x $every_user ] || $every_user stop"
before_remove="$every_user stop
$every_user leave"
read -r -d '' after_remove <<'END' || true
if [ -e /sys/kernel/security/apparmor/profiles ] && grep -q '^dsl-container ' /sys/kernel/security/apparmor/profiles; then
    printf dsl-container > /sys/kernel/security/apparmor/.remove || true
fi
rm -f /var/run/dsl-updating
END
summary="Runs Linux distributions beside your own, with their apps in your desktop's windows"
description="Desktop Subsystem for Linux (DSL) runs a real Linux kernel as a program of this
computer, without a virtual machine, and whole distributions on it. Their apps
have windows and menu entries of their own on your desktop."
licence="Apache-2.0 AND GPL-2.0-only AND LGPL-2.1-or-later"
deb_depends="libc6 (>= $glibc), libgcc-s1, libcap2-bin, util-linux, curl"
deb_recommends="systemd, libpipewire-0.3-0 | libpipewire-0.3-0t64 | libpulse0, desktop-file-utils$settings_needs"
conffiles=/etc/apparmor.d/dsl-container
rpm_requires="Requires:       glibc >= $glibc
Requires:       libgcc
Requires:       libcap
Requires:       util-linux
Requires:       /usr/bin/curl
Recommends:     pipewire-libs${settings:+
Recommends:     gtk4
Recommends:     libadwaita}"
rpm_files="/usr/bin/dsl
%dir /usr/lib/dsl
/usr/lib/dsl/bin
/usr/lib/dsl/packaging
%dir /etc/apparmor.d
%config(noreplace) /etc/apparmor.d/dsl-container
%doc /usr/share/doc/$package
$settings_files"
make_packages
