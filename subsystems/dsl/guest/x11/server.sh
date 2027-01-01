#!/usr/bin/env bash
# Makes the X server that a distribution without one of its own shows its X11 apps with:
#
#   server.sh <x86_64|arm64> <empty folder>
#
# It goes into the folder `x-server` beside dsl-hostd, which shows it to the guest where the host shows
# windows. It is not in the first files, which every host has in memory: until an X11 app starts nobody
# reads it, and then its pages are those of the host's file, once for all distributions.
#
# It has its own C library (musl), loader and libraries, so it needs nothing of a distribution but
# /bin/sh, whichever C library that has. The distribution's own files stay as they are. It is Xwayland,
# built without the GPU: only a server that loads the distribution's own GPU driver can use one, and where
# there is a driver the distribution's own Xwayland is used (compositor/src/server/xwayland.linux.rs).
#
# make.sh does the work in a container of Alpine Linux, whose C library is musl, on Linux on the
# processor that the server is for. That needs Docker.
set -euo pipefail

processor="${1:?usage: server.sh <x86_64|arm64> <empty folder>}"
folder="${2:?usage: server.sh <x86_64|arm64> <empty folder>}"
case "$processor" in
    x86_64) machine=x86_64 ;;
    arm64) machine=aarch64 ;;
    *)
        echo "the processor is x86_64 or arm64, not $processor" >&2
        exit 2
        ;;
esac
if [[ "$(uname -s)" != Linux || "$(uname -m)" != "$machine" ]]; then
    echo "the X server is built on Linux on $machine" >&2
    exit 1
fi
# Alpine Linux 3.23. The packages come from its archive, which has the fixes of that version alone.
image=alpine:3.23@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2
own="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
mkdir -p "$folder"
folder="$(cd "$folder" && pwd)"
docker run --rm --volume "$own:/own:ro" --volume "$folder:/made" "$image" \
    sh /own/make.sh "$machine" "$(id -u):$(id -g)"
du -sh "$folder"
cat "$folder/VERSIONS"
