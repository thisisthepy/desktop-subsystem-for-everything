#!/bin/sh
# Opens DSX Settings at the end of a first installation, which the package runs as the administrator:
#
#   open-settings.sh
#
# It opens for the person who looks at the installer, and as that person. It stays closed after an update,
# after `installer` in a terminal, and when a tool of an administrator's installs the package, which shows
# no installer to anybody.
set -u

first="$(dirname "$0")/first"
app="${DSL_SETTINGS_APP:-/Applications/DSX Settings.app}"
[ -e "$first" ] || exit 0
rm -f "$first"
[ -z "${COMMAND_LINE_INSTALL:-}" ] || exit 0
[ -e "$app" ] || exit 0
user="$(stat -f %Su /dev/console)"
case "$user" in "" | root | _*) exit 0 ;; esac
pgrep -x -u "$user" Installer >/dev/null || exit 0
/bin/launchctl asuser "$(id -u "$user")" /usr/bin/sudo -u "$user" /usr/bin/open "$app" ||
    echo "DSX Settings did not open; it is in the folder of the applications" >&2
exit 0
