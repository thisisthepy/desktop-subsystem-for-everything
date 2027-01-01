#!/usr/bin/env bash
# Builds DSL's kernel: the core's kernel (dsx/kernel/linux/) with the options of dsl.config on
# top. Everything the core's build.sh takes (the stage, DSX_KERNEL_ARCH, DSX_KERNEL_SRC) is
# passed on; its output goes to its own folder, apart from DSA's kernel. DSL_KERNEL_LOOKS=1 adds
# looks.config, for a test that has the kernel say why it stands still.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
revision="$(grep -v '^#' "$repo/dsx/kernel/linux/revision" | tr -d '[:space:]')"
variant=
[[ "${DSX_KERNEL_ARCH:-x86_64}" == x86_64 ]] || variant="-$DSX_KERNEL_ARCH"
[[ -z "${DSX_KERNEL_HOST:-}" ]] || variant="$variant-$DSX_KERNEL_HOST"
default_out="$repo/.scratch/kernel-dsl/$revision/out$variant"
export DSX_KERNEL_OUT="${DSX_KERNEL_OUT:-$default_out}"
export DSX_KERNEL_CONFIG="$here/dsl.config"
if [[ "${DSL_KERNEL_LOOKS:-}" == 1 ]]; then
    mkdir -p "$DSX_KERNEL_OUT"
    cat "$here/dsl.config" "$here/looks.config" > "$DSX_KERNEL_OUT/dsl-looks.config"
    export DSX_KERNEL_CONFIG="$DSX_KERNEL_OUT/dsl-looks.config"
fi
exec "$repo/dsx/kernel/linux/build.sh" "$@"
