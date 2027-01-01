# What the installer test asks of a Linux or macOS computer with DSL, before, with and without it.
# Source it:
#
#   . .github/scripts/installer/installed.sh

if [ "$(uname)" = Darwin ]; then
    programs=/usr/local/lib/dsl/bin
    state="Library/Application Support/DSL"
else
    programs=/usr/lib/dsl/bin
    state=.local/share/dsl
fi

fail() { echo "::error::$*"; exit 1; }

# Every file of the computer where a package may put one, for a comparison.
files() {
    local places=(/usr /etc /opt /root)
    [ "$(uname)" = Linux ] || places=(/usr/local /private/etc /opt /Applications /Library/LaunchAgents /Library/LaunchDaemons)
    sudo find "${places[@]}" -xdev | LC_ALL=C sort
}

# The processes that run DSL's programs, as "<process> <program>".
processes() {
    if [ "$(uname)" = Darwin ]; then
        ps -axo pid=,comm= | grep " $programs/" || true
    else
        sudo find /proc -maxdepth 2 -name exe -path '/proc/[0-9]*' -printf '%h %l\n' 2>/dev/null \
            | sed -n "s|^/proc/\([0-9]*\) \($programs/.*\)|\1 \2|p"
    fi
}

# as_second <command>...: runs a command as the second user, in a session of that user's.
as_second() {
    if [ "$(uname)" = Darwin ]; then
        sudo -H -u dsl-second "$@"
    else
        local id; id="$(id -u dsl-second)"
        sudo -H -u dsl-second env "XDG_RUNTIME_DIR=/run/user/$id" \
            "DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/$id/bus" "$@"
    fi
}

# No file of the package can be changed by a user, and only the guard has a privilege.
check_rights() {
    local open; open="$(sudo find "$programs" "$(dirname "$programs")/packaging" \( ! -user root -o -perm -0002 -o -perm -4000 -o -perm -2000 \))"
    [ -z "$open" ] || fail "a user could change $open"
}

# check_shut_down <home>: its Linux was shut down, and not cut off, when it last ran. The guest's
# first process says so once the distribution's systemd has powered itself off, and the log is
# kept until the next start.
check_shut_down() {
    sudo grep 'dsl-init: .* powered off' "$1/$state/dsl.log" && return
    sudo cat "$1/$state/dsl.log" || true
    fail "Linux of $1 was not shut down"
}

# What is left of DSL in a home: the distributions, and the list of them.
check_home() {
    local left; left="$(sudo ls -A "$1/$state" | grep -vx -e distros -e installed || true)"
    [ -z "$left" ] || fail "the removal left $left in $1"
    sudo test -d "$1/$state/distros/$2" || fail "$1 lost $2"
}

# check_terminal <count>: how many profiles of DSL's the user's terminal program has: Konsole's on Linux,
# and the files that Terminal takes one from on macOS.
check_terminal() {
    local folder="$HOME/.local/share/konsole" ending=profile found
    [ "$(uname)" = Linux ] || { folder="$HOME/$state/terminal"; ending=terminal; }
    found="$(find "$folder" -name "* (DSL).$ending" 2>/dev/null | wc -l | tr -d ' ')"
    [ "$found" = "$1" ] || fail "$folder has $found profiles of DSL's, not $1"
}

# at_a_terminal <command>...: runs a command as a terminal does, where sudo can ask.
at_a_terminal() {
    python3 -B -c 'import os, pty, sys; sys.exit(os.waitstatus_to_exitcode(pty.spawn(sys.argv[1:])))' "$@"
}

# The version of the list of releases in a folder. A list is JSON, over one line or many.
listed_version() {
    sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$(ls "$1"/program-*.json | head -n 1)"
}

# check_offered <folder>: puts a newer DSL and its list where the installed one looks for them. DSL
# finds it, and takes no list that the project did not sign.
check_offered() {
    local list version; version="$(listed_version "$1")"
    cp -r "$1" /tmp/dsl-update
    for list in /tmp/dsl-update/program-*.json; do
        cp "$list.sig" "$list.kept"
        printf '%0128d' 0 > "$list.sig"
    done
    if dsl update --stop < /dev/null 2> why; then fail "DSL took a list that nobody signed"; fi
    grep -F sign why || fail "of a list that nobody signed, dsl update says $(cat why)"
    for list in /tmp/dsl-update/program-*.json; do mv "$list.kept" "$list.sig"; done
    dsl update --check | grep -F "DSL $version is available" || fail "dsl update --check does not offer $version"
}

# updated <folder>: the DSL of that folder is installed, and says so.
updated() { dsl --version | tee /dev/stderr | grep -Fx "DSL $(listed_version "$1")" || fail "DSL was not updated"; }
