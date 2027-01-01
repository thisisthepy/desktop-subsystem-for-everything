#!/usr/bin/env bash
# Fetches the kernel's source at the pinned revision, puts this folder's architecture into
# it, and builds as far as the stage asked for:
#
#   build.sh config    the configuration (tinyconfig for this architecture)
#   build.sh prepare   also the headers every file is compiled against
#   build.sh vmlinux   also the kernel itself
#
# DSX_KERNEL_ARCH names the processor the kernel is built for, which is the host's own: x86_64
# (the default) or arm64. DSX_KERNEL_SRC names a checkout to use as it is (nothing is fetched,
# and only arch/hosted in it is replaced). DSX_KERNEL_OUT names the output folder, by default
# out for x86_64 and out-arm64 for arm64. DSX_KERNEL_TEST_INIT=1 puts the test program of that
# processor (tests/init.S, tests/init_arm64.S) into the kernel as its first program, /init, with
# the options it needs (tests/first-program.config), and the name of another such file puts that
# one in. DSX_KERNEL_CONFIG names a file of options
# that one guest needs on top of the ones every guest has. DSX_KERNEL_HOST=macos builds the kernel
# for macOS on Apple silicon (arm64 only): the patches in macos/ are applied to a checkout of its
# own (src-macos), and macos/macos.config is added, so the other hosts' kernels stay as they are.
# DSX_KERNEL_ARCH=wasm builds it for a browser, as WebAssembly that runs ARM64's programs, the same
# way: with what is in wasm/, in src-wasm and out-wasm. Its last stage makes vmlinux.wasm, and
# needs LLVM 19 or later, Binaryen and python3. LLVM=-22 names LLVM's version, as for any kernel.
set -euo pipefail

stage="${1:-vmlinux}"
case "$stage" in
    config | prepare | vmlinux) ;;
    *)
        echo "usage: build.sh [config|prepare|vmlinux]" >&2
        exit 2
        ;;
esac

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
revision="$(grep -v '^#' "$here/revision" | tr -d '[:space:]')"
work="$repo/.scratch/kernel-core/$revision"
[[ "${DSX_KERNEL_ARCH:-}" == wasm ]] && DSX_KERNEL_HOST=wasm
case "${DSX_KERNEL_HOST:-}" in
    '') host_src=src host_out= ;;
    macos)
        if [[ "${DSX_KERNEL_ARCH:-}" != arm64 ]]; then
            echo "a kernel for macOS is built for arm64 (DSX_KERNEL_ARCH=arm64)" >&2
            exit 2
        fi
        host_src=src-macos host_out=-macos
        ;;
    wasm)
        if [[ "${DSX_KERNEL_ARCH:-}" != wasm ]]; then
            echo "a kernel for a browser is built for WebAssembly (DSX_KERNEL_ARCH=wasm)" >&2
            exit 2
        fi
        host_src=src-wasm host_out=
        ;;
    *)
        echo "DSX_KERNEL_HOST is macos, wasm or empty, not $DSX_KERNEL_HOST" >&2
        exit 2
        ;;
esac
src="${DSX_KERNEL_SRC:-$work/$host_src}"
# The processor decides the compiler's target. Which code of arch/hosted is built follows from
# that target (HOSTED_ARM64 in its Kconfig), so the two never disagree.
case "${DSX_KERNEL_ARCH:-x86_64}" in
    x86_64) target=x86_64-linux-gnu test_init=init.S out="${DSX_KERNEL_OUT:-$work/out}" ;;
    arm64) target=aarch64-linux-gnu test_init=init_arm64.S out="${DSX_KERNEL_OUT:-$work/out-arm64$host_out}" ;;
    # The kernel's module and the guest's programs are for different processors here.
    wasm)
        target=wasm64-unknown-unknown guest_target=aarch64-linux-gnu
        test_init=init_arm64.S out="${DSX_KERNEL_OUT:-$work/out-wasm}"
        ;;
    *)
        echo "DSX_KERNEL_ARCH is x86_64, arm64 or wasm, not $DSX_KERNEL_ARCH" >&2
        exit 2
        ;;
esac

if [[ -z "${DSX_KERNEL_SRC:-}" && ! -e "$src/Makefile" ]]; then
    echo "fetching $revision into $src" >&2
    mkdir -p "$src"
    git -C "$src" init -q
    git -C "$src" fetch -q --depth 1 https://android.googlesource.com/kernel/common "$revision"
    git -C "$src" checkout -q FETCH_HEAD
fi

if [[ -n "${DSX_KERNEL_HOST:-}" ]]; then
    # Each patch once: one the checkout already has is left as it is.
    patch_checkout() {
        local patch
        for patch in "$here/$DSX_KERNEL_HOST"/*.patch; do
            if git -C "$src" apply --reverse --check "$patch" 2>/dev/null; then continue; fi
            git -C "$src" apply "$patch" || return 1
        done
    }
    if ! patch_checkout; then
        # The checkout has an older form of a patch: the files the patches name are taken from the
        # revision again, and every patch is applied to those.
        echo "the patches changed; applying them to the revision's own files" >&2
        while IFS=$'\t' read -r _ _ file; do
            git -C "$src" checkout -q HEAD -- "$file" 2>/dev/null || rm -f "$src/$file"
        done < <(git -C "$src" apply --numstat "$here/$DSX_KERNEL_HOST"/*.patch)
        patch_checkout
    fi
fi

rm -rf "$src/arch/hosted"
cp -r "$here/arch/hosted" "$src/arch/hosted"

mkdir -p "$out"
# The kernel's list of compiler targets has an entry for each architecture it knows, read
# before the architecture's own Makefile. This one's entry is given here instead.
llvm="${LLVM:-1}"
flags=(-C "$src" "O=$out" ARCH=hosted "LLVM=$llvm" CLANG_TARGET_FLAGS_hosted=$target "-j$(nproc)")
# What ends the names of LLVM's programs.
suffix=
[[ "$llvm" == -* ]] && suffix="$llvm"
if [[ "$target" == wasm64-* ]]; then
    # LLVM's linker for WebAssembly is a program of its own.
    flags+=("LD=wasm-ld$suffix")
fi
# The smallest configuration, and on top of it what this kernel needs to be worked on.
make -s "${flags[@]}" tinyconfig hosted.config
# An option whose needs are not met is dropped without a word. With a second file, what that one
# says of an option goes before the first's.
check_kept() {
    local option missed=0
    while read -r option; do
        if [[ -n "${2:-}" ]]; then
            local name="${option#\# }"
            name="${name%%[= ]*}"
            grep -qE "^(# )?$name[= ]" "$2" && continue
        fi
        case "$option" in
            CONFIG_*) grep -qxF "$option" "$out/.config" && continue ;;
            # One that cannot be on is not named at all.
            *) option="${option#\# }"
               option="${option%% *}"
               grep -q "^$option=" "$out/.config" || continue
               option="$option off" ;;
        esac
        echo "the kernel's configuration did not keep $option" >&2
        missed=1
    done < <(grep -E '^(CONFIG_|# CONFIG_.* is not set$)' <(tr -d '\r' < "$1"))
    [[ "$missed" == 0 ]] || exit 1
}
if [[ -n "${DSX_KERNEL_HOST:-}" ]]; then
    own="$here/$DSX_KERNEL_HOST/$DSX_KERNEL_HOST.config"
    cat "$own" >> "$out/.config"
    make -s "${flags[@]}" olddefconfig
    check_kept "$own"
fi
check_kept "$here/arch/hosted/configs/hosted.config" "${own:-}"
if [[ -n "${DSX_KERNEL_CONFIG:-}" ]]; then
    # An option given twice takes its last value.
    cat "$DSX_KERNEL_CONFIG" >> "$out/.config"
    make -s "${flags[@]}" olddefconfig
    check_kept "$DSX_KERNEL_CONFIG"
fi
# What nobody named is what was decided for it. A file of options that names one of these is taken at its word.
named="$out/named.config"
cat ${own:+"$own"} ${DSX_KERNEL_CONFIG:+"$DSX_KERNEL_CONFIG"} < /dev/null > "$named"
check_kept "$here/arch/hosted/configs/decided.config" "$named"
# And nothing is as it is only because the smallest kernel has it so.
cat "$here/arch/hosted/configs/hosted.config" >> "$named"
while read -r option; do
    grep -qxF "$option" "$out/.config" || continue
    grep -qE "^(# )?${option%%=*}[= ]" "$named" && continue
    echo "tinyconfig chose $option, and nobody decided it: say in hosted.config what it is to be" >&2
    exit 1
done < <(grep -hE '^CONFIG_' "$src"/kernel/configs/tiny*.config)
if [[ -n "${DSX_KERNEL_TEST_INIT:-}" ]]; then
    # A kernel carries its first files inside itself. The test kernel's are one program.
    program="$DSX_KERNEL_TEST_INIT"
    if [[ "$program" == 1 ]]; then
        program="$here/tests/$test_init"
        cat "$here/tests/first-program.config" >> "$out/.config"
        make -s "${flags[@]}" olddefconfig
        check_kept "$here/tests/first-program.config" "${own:-}"
    fi
    mkdir -p "$out/test-init"
    "clang$suffix" --target=${guest_target:-$target} -nostdlib -static -fuse-ld=lld \
        -o "$out/test-init/init" "$program"
    if [[ "$program" == "$here/tests/init.S" ]]; then
        # The same up to where it has a program run in new processes, many times as often, and no further
        # (disk.sh, .github/scripts/kernel/again.sh).
        "clang$suffix" --target=$target -DONLY_RUNS=4000 -nostdlib -static -fuse-ld=lld \
            -o "$out/test-init/init-4000" "$program"
    fi
    # The programs in C have no library. For arm64 the compiler would call one for what is atomic.
    alone=(--target=${guest_target:-$target} -O2 -ffreestanding -fno-stack-protector -nostdlib -static -fuse-ld=lld)
    [[ "${guest_target:-$target}" != aarch64-* ]] || alone+=(-mno-outline-atomics)
    # The program on the test program's disk (tests/disk.sh) that times the kernel's answers.
    "clang$suffix" "${alone[@]}" -o "$out/test-init/cost" "$here/tests/cost.c"
    # And the one that says what a large file takes to read and to map.
    "clang$suffix" "${alone[@]}" -o "$out/test-init/model" "$here/tests/model.c"
    # And the one that says whether its memory is where it asked for it.
    "clang$suffix" "${alone[@]}" -o "$out/test-init/places" "$here/tests/places.c"
    # And the one that has /data go back to what it was before Android's checkpoint.
    "clang$suffix" "${alone[@]}" -o "$out/test-init/checkpoint" "$here/tests/checkpoint.c"
    # And the one whose threads another process stops, reads and lets go of.
    "clang$suffix" "${alone[@]}" -o "$out/test-init/traced" "$here/tests/traced.c"
    # And the first program of a kernel that the host has write what it holds and end.
    "clang$suffix" "${alone[@]}" -o "$out/test-init/end" "$here/tests/end.c"
    # And of one that counts what mounts of an ext4 take.
    "clang$suffix" "${alone[@]}" -o "$out/test-init/mounts" "$here/tests/mounts.c"
    # And of one whose files are files of the host as they are.
    "clang$suffix" "${alone[@]}" -o "$out/test-init/plain" "$here/tests/plain.c"
    # And of one that starts many children, one after another.
    "clang$suffix" "${alone[@]}" -o "$out/test-init/children" "$here/tests/children.c"
    # And of one whose children try to reach the kernel's memory.
    "clang$suffix" "${alone[@]}" -o "$out/test-init/apart" "$here/tests/apart.c"
    # And of one that writes much new memory in order.
    "clang$suffix" "${alone[@]}" -o "$out/test-init/walks" "$here/tests/walks.c"
    # And of one that starts thousands of children.
    "clang$suffix" "${alone[@]}" -o "$out/test-init/spawns" "$here/tests/spawns.c"
    # And of one whose threads sleep and wake each other.
    "clang$suffix" "${alone[@]}" -o "$out/test-init/wakes" "$here/tests/wakes.c"
    # And of one whose programs compute while their share of the processors changes.
    "clang$suffix" "${alone[@]}" -o "$out/test-init/shares" "$here/tests/shares.c"
    # And of one whose programs have filters for their calls.
    "clang$suffix" "${alone[@]}" -o "$out/test-init/filters" "$here/tests/filters.c"
    # And of one whose programs have a file mapped while its pages are dropped.
    "clang$suffix" "${alone[@]}" -o "$out/test-init/shortage" "$here/tests/shortage.c"
    # With the console's node, as a guest's own first files have it: the kernel opens it for
    # the program before running it.
    printf 'dir /dev 0755 0 0\ndir /proc 0755 0 0\ndir /dev/pts 0755 0 0\ndir /host 0755 0 0\nnod /dev/console 0600 0 0 c 5 1\nfile /init %s 0755 0 0\n' \
        "$out/test-init/init" > "$out/test-init/files"
    "$src/scripts/config" --file "$out/.config" \
        --set-str INITRAMFS_SOURCE "$out/test-init/files"
    make -s "${flags[@]}" olddefconfig
fi
echo "configured: $out/.config" >&2
[[ "$stage" == config ]] && exit 0

# DSX_KERNEL_KEEP_GOING: go on past a file that does not compile, to see every error at once.
make -s ${DSX_KERNEL_KEEP_GOING:+-k} "${flags[@]}" prepare
[[ "$stage" == prepare ]] && exit 0

if [[ "$target" == wasm64-* ]]; then
    # The kernel's own link reads and writes ELF. link.py does what it does for WebAssembly.
    make -s ${DSX_KERNEL_KEEP_GOING:+-k} "${flags[@]}" link_wasm_parts
    python3 "$here/wasm/link.py" --out "$out" --llvm-suffix "$suffix"
    echo "built: $out/vmlinux.wasm" >&2
    exit 0
fi

# Whether what guards the kernel's branches is what this revision asks for, and is in what was built.
"$here/tests/defences.sh" source "$src"
make -s ${DSX_KERNEL_KEEP_GOING:+-k} "${flags[@]}" vmlinux
"$here/tests/defences.sh" built "$out/vmlinux" "$out/.config" "${target%%-*}" "$suffix"
echo "built: $out/vmlinux" >&2
