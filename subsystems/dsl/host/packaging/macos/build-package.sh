#!/usr/bin/env bash
# Makes DSL's installer package for a Mac with Apple silicon, from programs already built:
#
#   build-package.sh --version <x.y.z[-dev.n]> --out <folder> --programs <folder>
#                    --kernel <vmlinux> --first-files <cpio> --licenses <folder of notices.py>
#                    [--settings <DSX Settings.app>]
#                    [--pieces <folder of the lists of system-pieces.sh>]
#
# It installs:
#
#   /usr/local/lib/dsl/bin/           the programs, the guest's kernel and its first files
#   /usr/local/lib/dsl/packaging/     what the package runs, and uninstall.sh
#   /usr/local/bin/dsl                the command
#   /usr/local/share/doc/dsl/         the licences
#   /Applications/DSX Settings.app    with --settings: a link to the settings app beside the
#                                     programs
#
# Everything a user has is in that user's ~/Library/Application Support/DSL.
#
# DSL_SIGN_IDENTITY signs the programs with that identity of the keychain and
# DSL_INSTALLER_IDENTITY the package; without them the programs are signed ad hoc, which runs on
# this Mac and on one whose user allows it, and the package is not signed.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
version= out= programs= kernel= first_files= licenses= settings= pieces=

die() { echo "build-package.sh: $*" >&2; exit 1; }

while [[ $# -gt 0 ]]; do
    [[ $# -ge 2 ]] || die "$1 needs a value"
    case "$1" in
        --version) version="$2" ;;
        --out) out="$2" ;;
        --programs) programs="$2" ;;
        --kernel) kernel="$2" ;;
        --first-files) first_files="$2" ;;
        --licenses) licenses="$2" ;;
        --settings) settings="$2" ;;
        --pieces) pieces="$2" ;;
        *) die "unknown option $1" ;;
    esac
    shift 2
done
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-dev\.[0-9]+)?$ ]] \
    || die "\"$version\" is neither a release's version (0.1.0) nor a development build's (0.1.0-dev.7)"
[[ -n "$out" ]] || die "name the output folder with --out"
out="$(mkdir -p "$out" && cd "$out" && pwd)"
work="$out/work"
stage="$work/root/usr/local"
rm -rf "$work"
mkdir -p "$stage/lib/dsl/bin" "$stage/lib/dsl/packaging" "$stage/bin" "$stage/share/doc/dsl" "$work/resources"

# --- What an installed DSL opens, by the names it opens it with.
for program in dsl dsl-hostd dsl-open dsl-kernel dsl-process; do
    [[ -s "$programs/$program" ]] || die "the package would be without $program"
    install -m 0755 "$programs/$program" "$stage/lib/dsl/bin/"
done
[[ -s "$kernel" ]] || die "the package would be without the guest's kernel"
[[ -s "$first_files" ]] || die "the package would be without the guest's first files"
[[ "$(od -An -tu2 -j18 -N2 "$kernel" | tr -d ' ')" = 183 ]] || die "$kernel is not a kernel for arm64"
install -m 0644 "$kernel" "$stage/lib/dsl/bin/vmlinux"
install -m 0644 "$first_files" "$stage/lib/dsl/bin/dsl-first-files.cpio"
# The lists of the distributions that come in pieces.
[[ -z "$pieces" ]] || install -m 0644 "$pieces"/*.pieces "$stage/lib/dsl/bin/"
install -m 0755 "$here/dsl" "$stage/bin/dsl"
install -m 0755 "$here/../unix/every-user.sh" "$here/../unix/install-update.sh" \
    "$here/uninstall.sh" "$here/open-settings.sh" "$stage/lib/dsl/packaging/"
for text in NOTICE.txt LICENSE.txt gpl-2.0.txt crates.txt rust-library.html guest-libraries.txt; do
    [[ -s "$licenses/$text" ]] || die "the package would be without $text"
    install -m 0644 "$licenses/$text" "$stage/share/doc/dsl/"
done

# --- Signing. The two programs that make a compartment say so.
identity="${DSL_SIGN_IDENTITY:--}"
stamp=--timestamp
[[ "$identity" != - ]] || stamp=--timestamp=none
for program in dsl dsl-hostd dsl-open; do
    codesign --force "$stamp" --options runtime --sign "$identity" "$stage/lib/dsl/bin/$program"
done
for program in dsl-kernel dsl-process; do
    codesign --force "$stamp" --options runtime --entitlements "$here/dsl.entitlements" \
        --sign "$identity" "$stage/lib/dsl/bin/$program"
done

if [[ -n "$settings" ]]; then
    [[ -s "$settings/Contents/Info.plist" ]] || die "the package would be without the settings app"
    ditto "$settings" "$stage/lib/dsl/bin/DSX Settings.app"
    codesign --force "$stamp" --options runtime --sign "$identity" "$stage/lib/dsl/bin/DSX Settings.app"
    mkdir -p "$work/root/Applications"
    ln -s "/usr/local/lib/dsl/bin/DSX Settings.app" "$work/root/Applications/DSX Settings.app"
fi

# --- The package, in the installer's screens.
pkgbuild --root "$work/root" --install-location / --ownership recommended --scripts "$here/scripts" \
    --identifier org.thisisthepy.dsl --version "$version" "$work/dsl-component.pkg"
if command -v uv >/dev/null; then
    uv run --no-project "$here/pages.py" "$work/resources"
else
    python3 "$here/pages.py" "$work/resources"
fi
cp "$licenses/LICENSE.txt" "$work/resources/"
sips -Z 128 "$here/../windows/setup-ui/assets/logo.png" --out "$work/resources/background.png" >/dev/null
sed "s/@VERSION@/$version/" "$here/Distribution.xml" > "$work/Distribution.xml"
sign=()
[[ -z "${DSL_INSTALLER_IDENTITY:-}" ]] || sign=(--sign "$DSL_INSTALLER_IDENTITY")
productbuild --distribution "$work/Distribution.xml" --resources "$work/resources" --package-path "$work" \
    ${sign[@]+"${sign[@]}"} "$out/dsl-$version-macos-arm64.pkg"
rm -rf "$work"
ls -l "$out"/*.pkg
