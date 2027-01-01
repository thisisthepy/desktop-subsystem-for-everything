#!/usr/bin/env bash
# timed.sh <seconds> <command> [argument...]: `timeout` for a kernel in a Windows process. One
# that is still running after that many seconds says where each of its threads is before it is
# stopped, and this ends with 124 as `timeout` does. A stop that happens once in many runs can
# be looked at only where it happened.
#
# First what each thread of the guest and of its kernel waits for (tasks.py), from the kernel's file
# among the arguments, and what the host's network has: whose each port is, also those of the
# addresses in the file PEER_ADDRESS names, and how many packets said that nobody was there.
#
# With STANDS_STILL, the name of a file, that is done as soon as the command makes this file, which says that it
# waits for a kernel that stands still. With DUMPS, a folder, the memory of the kernel's process is kept there too.
#
# Then for each thread of the host's processes: its registers, the memory the code it runs is in
# (its "AllocationBase" is where the kernel starts, if it is the kernel's code), its calls as far as
# Windows knows them, and what is on its stack, where the kernel's own calls are.
set -u
seconds=$1
shift
debugger="/c/Program Files (x86)/Windows Kits/10/Debuggers/x64/cdb.exe"
# On ARM64 Windows the debugger is ARM64's, and the code's address and stack are pc and sp.
pc=rip sp=rsp
if [ "${PROCESSOR_ARCHITECTURE:-}" = ARM64 ]; then
  debugger="/c/Program Files (x86)/Windows Kits/10/Debuggers/arm64/cdb.exe"
  pc=pc sp=sp
fi

# A command in the background reads nothing unless it is given what this reads.
"$@" <&0 &
child=$!
for ((i = 0; i < seconds * 5; i++)); do
  if ! kill -0 "$child" 2> /dev/null; then
    wait "$child"
    exit $?
  fi
  if [ -n "${STANDS_STILL:-}" ] && [ -f "$STANDS_STILL" ]; then
    seconds="$((i / 5)) seconds, and it says that the kernel stands still"
    break
  fi
  sleep 0.2
done

of=$(cat "/proc/$child/winpid" 2> /dev/null || true)
# The command may be one that starts the kernel's process.
numbers() {
  for name in "$@"; do
    tasklist //FI "IMAGENAME eq $name" //FO CSV //NH 2> /dev/null
  done | tr -d '"\r' | cut -d, -f2 | grep -x '[0-9]*' || true
}
others=$(numbers dsx-process-kernel.exe dsl-kernel.exe)
case $seconds in *still) ;; *) seconds="$seconds seconds" ;; esac
echo "still running after $seconds"
here=$(cd "$(dirname "$0")" && pwd)
# Where the programs are, their symbols are too.
symbols="srv*"
image=
# A command that finds the kernel by itself has the folder with it and its programs in KERNEL_PROGRAMS.
for argument in "$@" ${KERNEL_PROGRAMS:+"$KERNEL_PROGRAMS/kernel.exe" "$KERNEL_PROGRAMS/vmlinux"}; do
  case $argument in
  *.exe)
    folder=$(cygpath -w "$(cd "$(dirname "$argument")" && pwd)")
    symbols="$folder;$folder\\deps;$symbols"
    ;;
  *vmlinux) image=$argument ;;
  esac
done
tasks() {
  [ -n "$image" ] || return 0
  for process in $others; do
    echo "== the tasks of the kernel in process $process, at $(date -u +%T)"
    timeout 60 python -I "$(cygpath -w "$here/tasks.py")" "$process" "$(cygpath -w "$image")" 2>&1 || true
  done
}
tasks
if [ -f "${PEER_ADDRESS:-}" ]; then
  # Two bytes of the family, two of the port and four of the address, 16 bytes each.
  echo "== the addresses the guest was given: $(od -An -tu1 -w16 "$PEER_ADDRESS" | awk '{ printf "%s%d.%d.%d.%d:%d", (NR > 1 ? ", " : ""), $5, $6, $7, $8, $3 * 256 + $4 }')"
fi
echo "== the host's sockets"
netstat.exe -ano 2>&1 || true
netstat.exe -s -p icmp 2>&1 || true
for process in $(printf '%s\n' "$of" "$others" | sort -u); do
  echo "== the threads of process $process"
  # What is to be done for each thread takes the rest of its line, so quitting is a line of
  # its own: after it on the same line it would end the look with the first thread.
  printf '%s\nq\n' "~*e .echo == thread; r; !vprot @$pc; k 20; dps @$sp L100; .echo" \
    | MSYS_NO_PATHCONV=1 timeout 120 "$debugger" -y "$symbols" -pv -p "$process" 2>&1 || true
done
if [ -n "${DUMPS:-}" ]; then
  mkdir -p "$DUMPS"
  for process in $others; do
    printf '%s\nq\n' ".dump /ma /o $(cygpath -w "$DUMPS")\\kernel-$process.dmp" \
      | MSYS_NO_PATHCONV=1 timeout 300 "$debugger" -pv -p "$process" > /dev/null 2>&1 || true
  done
  ls -l "$DUMPS"
fi
# There may be a hundred of them.
looks_until=$((SECONDS + 300))
for process in $(numbers dsx-process-host.exe dsl-process.exe); do
  [ "$SECONDS" -lt "$looks_until" ] || { echo "== the others are left out"; break; }
  echo "== the calls of the threads of the guest's process $process"
  printf '%s\nq\n' '~*k 20' \
    | MSYS_NO_PATHCONV=1 timeout 60 "$debugger" -y "$symbols" -pv -p "$process" 2>&1 | head -n 1000 || true
done
# Once more: a guest that is only slow is somewhere else by now.
tasks
taskkill //F //T //PID "$of" > /dev/null 2>&1 || true
wait "$child" 2> /dev/null
exit 124
