#!/usr/bin/env bash
# Puts DSX Settings into the files of a package for Linux, or into an installation: the program
# beside dsl, which starts it with `dsl settings`, its entry and icon in the desktop's menu, and what a
# software centre shows of it. A package's scripts run as the administrator with nobody's desktop, so they
# cannot open the app: the software centre has a button for that once it installed the package.
#
#   settings-app.sh <the built dsx-settings> [<root of the files>]
#
# The menu's entry names the program where a package has it, in /usr/lib/dsl/bin.
set -euo pipefail

program="$1"
root="${2:-}"
data="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../../../apps/settings/linux/data" && pwd)"
id=io.github.thisisthepy.DSX.Settings

install -D -m 0755 "$program" "$root/usr/lib/dsl/bin/dsx-settings"
install -D -m 0644 "$data/$id.desktop" "$root/usr/share/applications/$id.desktop"
install -D -m 0644 "$data/$id.metainfo.xml" "$root/usr/share/metainfo/$id.metainfo.xml"
install -D -m 0644 "$data/$id.svg" "$root/usr/share/icons/hicolor/scalable/apps/$id.svg"
