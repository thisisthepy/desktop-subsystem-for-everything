#!/usr/bin/env bash
# Whether containers and programs that sudo starts compute on the GPU, in a distribution of DSL's:
#
#   bash containers.sh [an image with PyTorch]
#
# It needs Docker of the distribution's own packages (`sudo apt install docker.io`, 29 or newer), a user
# who may use sudo, and first.py beside it. It fetches one image of about 70 MB, and takes away every
# container that it makes. With an image that has PyTorch, such as pytorch/pytorch, it also computes with
# that.
#
# `docker run --gpus all` is only looked at where NVIDIA's Container Toolkit is installed: without it Docker
# does not know the option, on any Linux and in WSL.
set -uo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
image=ghcr.io/astral-sh/uv:python3.12-bookworm-slim
gpu=(--device nvidia.com/gpu=all)
name="dsl-cuda-$$"
failed=0
trap 'sudo docker rm -f "$name" > /dev/null 2>&1' EXIT

# check <what> <what its output has> <command...>
check() {
    local what="$1" has="$2" said code
    shift 2
    said="$("$@" 2>&1)"
    code=$?
    if [ "$code" = 0 ] && grep -qF -- "$has" <<< "$said"; then
        echo "ok     $what"
    else
        echo "WRONG  $what (it ended with $code):"
        sed 's/^/         /' <<< "$said" | tail -n 12
        failed=1
    fi
}

# Loads the runtime by the name PyTorch has it by, and says from where it came.
which='import ctypes; ctypes.CDLL("libcudart.so.12"); print(open("/proc/self/maps").read())'
ours=/cuda-libraries/libcudart.so.12
# A variable of the caller's never gets to a program of sudo's: only this distribution's own value does.
mine='import os; print("LD_AUDIT is", os.environ.get("LD_AUDIT"))'

echo "== sudo"
check "sudo gives a program the runtime" "$ours" sudo python3 -c "$which"
check "sudo takes no such variable of the user's" "LD_AUDIT is /usr/lib/dsl-cuda/audit.so" \
    env LD_AUDIT=/tmp/of-the-user.so sudo python3 -c "$mine"
check "a program of sudo's computes" "CUDA" sudo python3 "$here/first.py"

echo "== containers"
check "Docker knows the GPU" "nvidia.com/gpu=all" sudo docker info
check "the image is there" "" sudo docker pull -q "$image"
check "nvidia-smi says what the GPU is" "GPU 0" sudo docker run --rm "${gpu[@]}" "$image" nvidia-smi -L
said="$(sudo docker run --rm "${gpu[@]}" "$image" nvidia-smi 2>&1)"
if grep -q "NVIDIA-SMI" <<< "$said" && ! grep -qi '\.exe\|Processes' <<< "$said"; then
    echo "ok     its summary names no program of the host"
else
    echo "WRONG  its summary: $said"
    failed=1
fi
run=(sudo docker run --rm -v "$here/first.py:/first.py:ro")
check "a program computes" "CUDA" "${run[@]}" "${gpu[@]}" "$image" uv run -q --no-project /first.py
check "so does one of another user" "CUDA" \
    "${run[@]}" --user 1234 -e HOME=/tmp "${gpu[@]}" "$image" uv run -q --no-project /first.py
check "so does one with no network and nothing to write" "CUDA" \
    "${run[@]}" --network none --read-only --tmpfs /tmp -e HOME=/tmp "${gpu[@]}" "$image" python3 /first.py
check "the first GPU by its number" "GPU 0" \
    sudo docker run --rm --device nvidia.com/gpu=0 "$image" nvidia-smi -L
check "a program with a runtime of its own gets the host's" "$ours" \
    sudo docker run --rm "${gpu[@]}" "$image" python3 -c "$which"
sudo docker run -d --name "$name" "${gpu[@]}" "$image" sleep 600 > /dev/null
check "so does one that is started later" "$ours" sudo docker exec "$name" python3 -c "$which"
check "so does one without any variables" "$ours" \
    sudo docker exec "$name" env -i /usr/local/bin/python3 -c "$which"
if sudo docker run --rm "$image" python3 -c "$which" > /dev/null 2>&1; then
    echo "WRONG  a container that was given no GPU has CUDA"
    failed=1
else
    echo "ok     a container that was given no GPU has none"
fi
if command -v nvidia-cdi-hook > /dev/null; then
    check "--gpus all" "GPU 0" sudo docker run --rm --gpus all "$image" nvidia-smi -L
    check "--gpus 1" "CUDA" "${run[@]}" --gpus 1 "$image" python3 /first.py
else
    echo "-      --gpus all: NVIDIA's Container Toolkit is not installed"
fi
if [ $# -gt 0 ]; then
    torch='import torch; a = torch.rand(999, 999, device="cuda"); print("sum", (a @ a).sum().item())'
    check "PyTorch computes" "sum" sudo docker run --rm "${gpu[@]}" "$1" python3 -c "$torch"
fi
exit "$failed"
