#!/usr/bin/env bash
# Whether a kernel guards its own branches and its reads of a program's memory against what a program can
# have the processor guess, as the same revision's own arch/x86 and arch/arm64 do.
#
#   defences.sh source <kernel source>
#       Fails when what the kernel chooses for each processor is other than what this repository was written
#       for (defences.sums): somebody has to read the change, follow it in dsx/syscall/defences_x86_64.rs,
#       defences_aarch64.rs, the ways into the kernel (dsx/syscall/door_*.rs) and arch/hosted, and then take
#       the new sums with `defences.sh sums <kernel source>`.
#   defences.sh sums <kernel source>
#       Prints them.
#   defences.sh built <vmlinux> <.config> <x86_64|aarch64> [suffix of the LLVM tools]
#       Fails when the machine code has a branch that goes by none of the guarded functions, or lacks one of
#       the barriers.
#
# build.sh runs the first before it builds a kernel and the last on what it built.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# The parts of the kernel's source that hold the choices: whole files, or what lies between two lines.
parts() {
    local src="$1"
    part() { printf '%s  %s\n' "$(sha256sum | cut -d' ' -f1)" "$1"; }
    whole() { [[ -e "$src/$1" ]] || { echo "the kernel's source has no $1" >&2; exit 1; }; part "$1" < "$src/$1"; }
    between() {
        local found
        found="$(sed -n "$3" "$src/$1")"
        [[ -n "$found" ]] || { echo "$1 has no $2" >&2; exit 1; }
        printf '%s\n' "$found" | part "$1: $2"
    }
    whole arch/x86/kernel/cpu/bugs.c
    whole arch/x86/lib/retpoline.S
    between arch/x86/kernel/cpu/common.c cpu_vuln_whitelist '/ cpu_vuln_whitelist\[\]/,/^};/p'
    between arch/x86/kernel/cpu/common.c cpu_vuln_blacklist '/ cpu_vuln_blacklist\[\]/,/^};/p'
    between arch/x86/kernel/cpu/common.c cpu_set_bug_bits '/^static void __init cpu_set_bug_bits(/,/^}/p'
    between arch/x86/entry/entry_64.S clear_bhb_loop '/^SYM_FUNC_START(clear_bhb_loop)/,/^SYM_FUNC_END(clear_bhb_loop)/p'
    whole arch/arm64/kernel/proton-pack.c
}

case "${1:-}" in
sums)
    parts "$2"
    ;;
source)
    now="$(parts "$2")"
    if ! changed="$(diff <(grep -v '^#' "$here/defences.sums" | tr -d '\r') <(printf '%s\n' "$now"))"; then
        echo "the kernel chooses otherwise than before what guards its branches on a processor:" >&2
        printf '%s\n' "$changed" | sed -n 's/^> [0-9a-f]*  /  /p' >&2
        echo "Read what changed there between the two revisions, follow it as $0 says, and" >&2
        echo "then write the sums anew: $0 sums <kernel source>" >&2
        exit 1
    fi
    ;;
built)
    kernel="$2" config="$3" arch="$4" suffix="${5:-}"
    code="$(mktemp)"
    trap 'rm -f "$code"' EXIT
    "llvm-objdump$suffix" -d --no-show-raw-insn "$kernel" > "$code"
    awk -v arch="$arch" '
        # Functions that hold the branches the others go by, or that run in the kernel'"'"'s own process alone.
        function guarded(name) {
            return name ~ /^(hosted_branches|__hosted_branches|__x86_|hosted_inside_tail)/
        }
        function outside(name) { return name ~ /^(hosted_take_over|hosted_interrupt_)/ }
        function wrong(what) {
            if (++faults <= 20) printf "%s: %s\n", name, what > "/dev/stderr"
        }
        /^[0-9a-f]+ <.*>:$/ { name = $2; gsub(/[<>:]/, "", name); functions++; next }
        arch == "x86_64" && /\t(call|callq|jmp|jmpq)[ \t]+\*/ && !guarded(name) { wrong("a branch to an address that the processor guesses:" $0) }
        arch == "x86_64" && /\t(ret|retq)([ \t]|$)/ && !guarded(name) && !outside(name) { wrong("a return of its own:" $0) }
        arch == "x86_64" && /\tlfence/ { has["lfence", name] = 1 }
        arch == "x86_64" && /\tsbb/ { has["mask", name] = 1 }
        arch == "aarch64" && /\t(csdb|hint[ \t]+#(20|0x14))/ { has["mask", name] = 1 }
        arch == "aarch64" && /\tmsr[ \t]+(PAN|pan)/ { has["pan", name] = 1 }
        END {
            if (functions < 1000) { print "the kernel has no code to look at" > "/dev/stderr"; exit 1 }
            wanted["mask", "hosted_direct_bytes"] = "the address of a program is masked"
            wanted["mask", "hosted_direct_cmpxchg"] = "the address of a program is masked"
            wanted["mask", "hosted_guest_syscall"] = "the number of a call is masked"
            if (arch == "x86_64") wanted["lfence", "_copy_from_user"] = "a copy waits for the check of its address"
            else wanted["pan", "hosted_direct_word"] = "the program'"'"'s memory is opened and closed"
            for (one in wanted) if (!(one in has)) {
                split(one, of, SUBSEP); name = of[2]; wrong("not so any more: " wanted[one])
            }
            if (faults) { printf "%d places in the kernel are not guarded\n", faults > "/dev/stderr"; exit 1 }
        }' "$code"
    # A program that nobody trusts gives the kernel no code of its own to run.
    if grep -qx 'CONFIG_BPF_SYSCALL=y' "$config" && ! grep -qx 'CONFIG_BPF_UNPRIV_DEFAULT_OFF=y' "$config"; then
        echo "every program may load BPF's programs (CONFIG_BPF_UNPRIV_DEFAULT_OFF)" >&2
        exit 1
    fi
    echo "the kernel's branches and its reads of a program's memory are guarded" >&2
    ;;
*)
    sed -n 's/^# \{0,1\}//; 2,18p' "${BASH_SOURCE[0]}" >&2
    exit 2
    ;;
esac
