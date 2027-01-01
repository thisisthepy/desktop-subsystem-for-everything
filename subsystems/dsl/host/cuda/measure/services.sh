#!/usr/bin/env bash
# Whether a service of the system that comes with NVIDIA's CUDA runtime computes on the GPU in a distribution of
# DSL's, as Ollama does, and whether the others are left as they were:
#
#   bash services.sh
#
# It needs a user who may use sudo. It fetches NVIDIA's runtime as PyPI has it, a few MB, into /opt/dsl-check,
# makes three services that begin with dsl-check, and takes all of it away at the end.
set -uo pipefail
place=/opt/dsl-check
units=/etc/systemd/system
heard=/var/lib/dsl-cuda/services/dsl-check-heard.service
failed=0
scratch="$(mktemp -d)"
clean() {
    sudo systemctl stop dsl-check-beside dsl-check-heard dsl-check-other 2> /dev/null
    sudo rm -rf "$place" "$units"/dsl-check-*.service "$heard" "$scratch"
    sudo systemctl daemon-reload
}
trap clean EXIT
sudo rm -f "$heard"

# says <what> <the word that has to be there> <the text>
says() {
    if grep -qF -- "$2" <<< "$3"; then
        echo "ok     $1"
    else
        echo "WRONG  $1:"
        sed 's/^/         /' <<< "$3" | tail -n 12
        failed=1
    fi
}

python3 - "$scratch" <<'P' || exit 2
import io, json, pathlib, sys, urllib.request, zipfile
said = json.load(urllib.request.urlopen("https://pypi.org/pypi/nvidia-cuda-runtime-cu12/json"))
import platform
wheel = next(f for f in said["urls"] if f["filename"].endswith(f"{platform.machine()}.whl") and "linux" in f["filename"])
files = zipfile.ZipFile(io.BytesIO(urllib.request.urlopen(wheel["url"]).read()))
name = next(n for n in files.namelist() if n.endswith("/libcudart.so.12"))
(pathlib.Path(sys.argv[1]) / "libcudart.so.12").write_bytes(files.read(name))
P
cat > "$scratch/run.py" <<'P'
import ctypes, sys, time
runtime = ctypes.CDLL(sys.argv[1])
count = ctypes.c_int()
error = runtime.cudaGetDeviceCount(ctypes.byref(count))
whose = "the host's" if "/cuda-libraries/libcudart" in open("/proc/self/maps").read() else "its own"
print(f"error {error}, {count.value} GPUs, by {whose} runtime", flush=True)
time.sleep(600)
P
# The first has its runtime where a publisher puts it. Of the second nobody can say where it is.
sudo install -D -m 644 -t "$place/beside/lib" "$scratch/libcudart.so.12"
sudo install -D -m 644 -t "$place/heard/some/where" "$scratch/libcudart.so.12"
sudo install -m 644 -t "$place/beside" "$scratch/run.py"
sudo install -m 644 -t "$place/heard" "$scratch/run.py"
unit() {
    printf '[Service]\nExecStart=%s\nRestart=always\nRestartSec=1\nDynamicUser=yes\n' "$2" |
        sudo tee "$units/dsl-check-$1.service" > /dev/null
}
unit beside "/usr/bin/python3 $place/beside/run.py $place/beside/lib/libcudart.so.12"
unit heard "/usr/bin/python3 $place/heard/run.py some/where/libcudart.so.12"
sudo sed -i "/^ExecStart/a WorkingDirectory=$place/heard" "$units/dsl-check-heard.service"
unit other "/usr/bin/sleep 600"
sudo systemctl daemon-reload
since="$(date '+%Y-%m-%d %H:%M:%S')"
sudo systemctl start dsl-check-beside dsl-check-heard dsl-check-other

# What a service wrote, once the line that says `$2` is there, or after a while without it.
wrote() {
    for _ in $(seq 40); do
        said="$(sudo journalctl -q -o cat --since "$since" -u "dsl-check-$1")"
        grep -qF -- "$2" <<< "$said" && break
        sleep 0.5
    done
    echo "$said"
}
given="LD_AUDIT=/usr/lib/dsl-cuda/audit.so"
says "a service with a runtime beside it has the host's at its first start" \
    "error 0, 1 GPUs, by the host's runtime" "$(wrote beside "error" | head -n 40)"
says "another is started again, and has it then" \
    "error 0, 1 GPUs, by the host's runtime" "$(wrote heard "by the host's runtime")"
says "it is known from then on" "$given" "$(systemctl show -p Environment dsl-check-heard)"
pid="$(systemctl show -p MainPID --value dsl-check-other)"
if [ -z "$(systemctl show -p Environment --value dsl-check-other)" ] &&
    [ "$pid" != 0 ] && ! sudo grep -q dsl-audit\\\|dsl-cuda "/proc/$pid/maps"; then
    echo "ok     a service without one has no variable and no library more"
else
    echo "WRONG  a service without one was changed"
    failed=1
fi
others="$(sudo grep -l dsl-cuda /proc/[0-9]*/maps 2> /dev/null | wc -l)"
echo "       $others programs of the distribution have the library that finds the host's runtime"
echo "       what looks for such services takes:"
sudo mkdir -p "$scratch/generated"
time sudo /run/dsl/parts/cuda/cuda-libraries/dsl-cuda-services "$scratch/generated"
exit "$failed"
