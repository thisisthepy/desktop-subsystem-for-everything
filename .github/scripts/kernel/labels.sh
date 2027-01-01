#!/usr/bin/env bash
# l_fr22_selinux_and_apparmor_each_refuse_while_the_other_goes_on: starts a kernel that has SELinux and
# AppArmor at once, with a small policy for each, and has its first program find that each refuses what
# its own policy refuses and lets the rest go on (dsx/kernel/linux/tests/labels/labels.c). Then it shows
# what the calls of the kernel take with and without SELinux beside AppArmor.
#
#   labels.sh <the kernel> <a guest's own kernel, without SELinux, or -> <folder to work in> <the kernel's program, after what limits its time>...
#
# DSX_KERNEL_ARCH is the processor of both kernels. It needs checkpolicy, apparmor_parser, clang, lld,
# cpio and python3.
set -euo pipefail
kernel=$1
plain=$2
work=$3
shift 3
here="$(cd "$(dirname "$0")" && pwd)"
source="$here/../../../dsx/kernel/linux/tests/labels"

alone=(-O2 -ffreestanding -fno-stack-protector -nostdlib -static -fuse-ld=lld)
case "${DSX_KERNEL_ARCH:-x86_64}" in
  x86_64) alone+=(--target=x86_64-linux-gnu) ;;
  arm64) alone+=(--target=aarch64-linux-gnu -mno-outline-atomics) ;;
  *) echo "labels.sh: there is no program for $DSX_KERNEL_ARCH" >&2; exit 2 ;;
esac
mkdir -p "$work/files"
clang "${alone[@]}" -o "$work/files/init" "$source/labels.c"
python3 "$source/policy.py" "$source/policy.conf" "$work/files/policy"
# The features a kernel has are taken from a list, not from the computer this runs on.
apparmor_parser --skip-cache --features-file /etc/apparmor.d/abi/kernel-5.4-vanilla \
  --ofile "$work/files/profile" "$source/profile"
ls -l "$work/files"
(cd "$work/files" && printf 'init\npolicy\nprofile\n' | cpio --quiet -o -H newc -R 0:0) > "$work/first.cpio"

# start <what it is called> <kernel> <its command line> <the program>...
start() {
  local name=$1 image=$2 line=$3 status=0
  shift 3
  "$@" --orders --memory 512 --first-files "$work/first.cpio" "$image" "$line" < /dev/null > "$work/$name.txt" 2>&1 || status=$?
  if [ "$status" -ne 0 ]; then
    cat "$work/$name.txt"
    echo "$name: the kernel's program ended with $status (124: it was still running when its time was up)" >&2
    return 1
  fi
}

start test "$kernel" "rdinit=/init" "$@"
cat "$work/test.txt"
if ! grep -qaF "labels: SELinux and AppArmor are at work together" "$work/test.txt"; then
  echo "SELinux and AppArmor are not at work together" >&2
  exit 1
fi

# The numbers are shown and decide nothing: a runner's processor is shared with others.
before="lsm=landlock,lockdown,yama,apparmor,bpf"
for turn in 1 2 3; do
  if [ "$plain" != - ]; then start "guest-$turn" "$plain" "rdinit=/init -- cost" "$@"; fi
  start "without-$turn" "$kernel" "$before rdinit=/init -- cost" "$@"
  start "idle-$turn" "$kernel" "rdinit=/init -- cost" "$@"
  start "policy-$turn" "$kernel" "rdinit=/init -- cost policy" "$@"
done
echo
echo "guest: the guest's own kernel; without: this kernel, with SELinux off; idle: SELinux has no policy;"
echo "policy: it enforces one. Each kernel started three times, in turns."
for name in guest without idle policy; do
  for turn in 1 2 3; do
    if [ -e "$work/$name-$turn.txt" ]; then
      grep -a -o "labels: cost: .*" "$work/$name-$turn.txt" | sed "s/^labels: cost:/$name $turn:/"
    fi
  done
done
