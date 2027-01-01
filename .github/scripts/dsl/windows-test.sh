#!/usr/bin/env bash
# Opens apps of a real Ubuntu in windows on this Linux computer, on a desktop without a screen that the
# test plays itself. For a Linux of the user's own, such as one in WSL2; CI has steps for the same tests.
#
#   windows-test.sh <parts> [<distribution> [<test>...]]
#
# <parts> is a folder with what is not built here: `vmlinux`, DSL's kernel (the artifact dsl-kernel-x86_64
# of the DSL test, or an installed DSL's), and `x-server`, the folder of the X server (dsl-x-server-x86_64),
# without which the tests with an X11 app fail. The distribution is ubuntu-24.04 or another of
# subsystems/dsl/distros/pins, and its image is downloaded once. Without a name all the tests run that need no
# GPU.
#
# Everything is built and kept in the tree this script is in, below .scratch/ and the target folders, so
# that tree is best a copy on Linux's own disk. A checkout on Windows gives one so, with the line ends Linux wants:
#
#   git -c core.autocrlf=false archive -o tree.tar HEAD
#   wsl -- bash -c 'mkdir -p ~/dsl-test && tar xf tree.tar -C ~/dsl-test'
#
# It changes two things of the computer, and says how to undo them: one program built here is given the
# privileges a package gives it, and where AppArmor runs, it is told of the programs. It asks sudo for them.
set -euo pipefail

parts="$(cd "${1:?usage: windows-test.sh <parts> [<distribution> [<test>...]]}" && pwd)"
id="${2:-ubuntu-24.04}"
shift; shift || true
tests=("$@")
if [ ${#tests[@]} = 0 ]; then
    tests=(
        windows::l_fr4_a_wayland_app_and_an_x11_app_each_open_one_window
        windows::l_fr4_l_fr6_an_app_that_a_shell_starts_opens_its_window
        windows::l_fr4_an_x11_app_opens_in_a_distribution_without_an_x_server
    )
fi
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
cd "$root"

case "$(uname -m)" in
    x86_64) arch=x86_64 musl=x86_64-unknown-linux-musl ;;
    aarch64) arch=arm64 musl=aarch64-unknown-linux-musl ;;
    *) echo "DSL has no kernel for $(uname -m)" >&2; exit 2 ;;
esac
missing=()
for tool in cargo rustup cc pkg-config cpio curl setcap sha256sum xz; do
    command -v "$tool" > /dev/null || missing+=("$tool")
done
pkg-config --exists xkbcommon 2> /dev/null || missing+=(libxkbcommon-dev)
if [ ${#missing[@]} != 0 ]; then
    echo "this needs: ${missing[*]}" >&2
    echo "on Ubuntu: sudo apt-get install build-essential pkg-config cpio curl libcap2-bin xz-utils attr llvm libxkbcommon-dev, and Rust from rustup.rs" >&2
    exit 2
fi
[ -f "$parts/vmlinux" ] || { echo "there is no vmlinux in $parts" >&2; exit 2; }
# The compositor is linked with this computer's C library and runs on the distribution's.
own="$(getconf GNU_LIBC_VERSION | cut -d' ' -f2)"
if [ "$id" = ubuntu-24.04 ] && [ "$(printf '%s\n' "$own" 2.39 | sort -V | tail -n 1)" != 2.39 ]; then
    echo "the compositor built here needs the C library $own, and $id has 2.39: use a Linux as old, or a newer distribution" >&2
    exit 2
fi

programs="$root/.scratch/dsl-windows/programs"
mkdir -p "$programs"
cp "$parts/vmlinux" "$programs/vmlinux"
if [ -d "$parts/x-server" ]; then
    rm -rf "$programs/x-server"
    cp -r "$parts/x-server" "$programs/x-server"
    # An artifact has no modes.
    chmod -R u+rwX,go+rX "$programs/x-server"
    chmod 0755 "$programs/x-server/Xwayland"
fi

echo "== the guest's first files"
rustup target add "$musl"
bash subsystems/dsl/guest/first-files.sh "$programs/dsl-first-files.cpio" "$arch"

echo "== DSL's programs"
(cd dsx && cargo build --release -p dsx-process --bin dsx-process-guard)
(cd subsystems/dsl
 cargo build --release -p dsl-host-core -p dsl-host-cuda --bins
 cargo build --release -p dsl-host-kernel --bin dsl-kernel
 cargo rustc --release -p dsl-host-kernel --bin dsl-process -- -C target-feature=+crt-static
 cargo test -p dsl-host-core --test boot --no-run)
# The one from before is the administrator's.
rm -f "$programs/dsx-process-guard"
cp dsx/target/release/dsx-process-guard subsystems/dsl/target/release/{dsl,dsl-hostd,dsl-open,dsl-cuda,dsl-kernel,dsl-process} "$programs"

echo "== the privileges a package gives"
bash .github/scripts/apparmor/allow-container-tests.sh "$programs"
sudo bash subsystems/dsl/host/packaging/linux/give-privileges.sh "$programs"

echo "== the image of $id"
image="$root/.scratch/dsl-windows/$id"
if [ ! -e "$image" ]; then
    read -r sum url < <(awk -v id="$id" -v arch="$arch" '$1 == id && $2 == arch { print $4, $7 }' subsystems/dsl/distros/pins) \
        || { echo "DSL has no $id for $arch" >&2; exit 2; }
    curl -fL --retry 3 -o "$image.part" "$url"
    echo "$sum  $image.part" | sha256sum -c
    mv "$image.part" "$image"
fi

# The name of a socket has 107 bytes at most, so the state is in a folder with a short name.
state="$(mktemp -d "${XDG_CACHE_HOME:-$HOME}/dsl-w.XXXX")"
done_with() {
    rm -rf "$state"
    echo "== to undo what was changed: sudo rm -f '$programs/dsx-process-guard'"
    if [ -e /etc/apparmor.d/dsl-container-tests ]; then
        echo "   sudo apparmor_parser -R /etc/apparmor.d/dsl-container-tests; sudo rm /etc/apparmor.d/dsl-container-tests"
    fi
}
trap done_with EXIT
export DSL_TEST_PROGRAMS="$programs" DSL_TEST_IMAGE="$image" DSL_TEST_DISTRIBUTION="$id" DSL_TEST_STATE="$state"
failed=()
for test in "${tests[@]}"; do
    echo "== $test in $id"
    log="$root/.scratch/dsl-windows/${test##*::}-$id.log"
    # A test that stands still is ended, and its service ends with its input.
    if (cd subsystems/dsl && timeout 900 cargo test -p dsl-host-core --test boot -- --ignored --exact --nocapture "$test") > "$log" 2>&1 \
        && grep -q '^test result: ok. 1 passed' "$log"; then
        grep -E '^== .*(a window after|from asking for it)' "$log" || true
        echo "   passed"
    else
        failed+=("$test")
        tail -n 60 "$log"
        echo "   failed: all it said is in $log"
    fi
done
if [ ${#failed[@]} != 0 ]; then echo "failed in $id: ${failed[*]}"; exit 1; fi
