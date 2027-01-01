# /// script
# requires-python = ">=3.10,<3.14"
# dependencies = ["nvidia-cuda-runtime-cu12==12.6.77"]
# ///
"""The least a program does on the GPU through NVIDIA's CUDA runtime, which PyTorch stands on.

    uv run --script runtime.py

Run it after first.py and before PyTorch. The runtime (`libcudart.so.12`) is a few megabytes and
the one the wheels of PyTorch come with. It makes the driver prove itself and uses its unnamed
tables, which first.py does not touch: when first.py passes and this does not, what fails is
between the runtime and the driver's library. It says each call that failed by its name and the
runtime's own error, and ends with 0 when the bytes came back as they were sent.
"""

import ctypes
import importlib.metadata
import sys

SIZE = 8 << 20
TO_DEVICE, FROM_DEVICE = 1, 2


def main() -> int:
    files = importlib.metadata.files("nvidia-cuda-runtime-cu12") or []
    library = next(str(file.locate()) for file in files if file.name == "libcudart.so.12")
    cuda = ctypes.CDLL(library)
    cuda.cudaGetErrorString.restype = ctypes.c_char_p
    cuda.cudaGetErrorName.restype = ctypes.c_char_p

    def call(name, *arguments):
        result = getattr(cuda, name)(*arguments)
        if result:
            said = cuda.cudaGetErrorName(result), cuda.cudaGetErrorString(result)
            sys.exit(f"{name}: error {result}, " + ", ".join(text.decode() for text in said))

    runtime, driver, count = ctypes.c_int(), ctypes.c_int(), ctypes.c_int()
    call("cudaRuntimeGetVersion", ctypes.byref(runtime))
    call("cudaDriverGetVersion", ctypes.byref(driver))
    print(f"runtime {runtime.value}, driver {driver.value}")
    call("cudaGetDeviceCount", ctypes.byref(count))
    print(f"{count.value} device(s)")

    size = ctypes.c_size_t(SIZE)
    memory, pinned, stream, event = (ctypes.c_void_p() for _ in range(4))
    call("cudaMalloc", ctypes.byref(memory), size)
    call("cudaMallocHost", ctypes.byref(pinned), size)
    call("cudaStreamCreate", ctypes.byref(stream))
    call("cudaEventCreate", ctypes.byref(event))
    sent = bytes(range(251)) * (SIZE // 251 + 1)
    sent = sent[:SIZE]
    plain = ctypes.create_string_buffer(SIZE)
    # Memory of the program that the driver was not told of goes there, and comes back to memory
    # that it was, on a stream.
    call("cudaMemcpy", memory, sent, size, TO_DEVICE)
    call("cudaMemcpyAsync", pinned, memory, size, FROM_DEVICE, stream)
    call("cudaEventRecord", event, stream)
    call("cudaEventSynchronize", event)
    call("cudaMemcpy", plain, memory, size, FROM_DEVICE)
    same = [ctypes.string_at(place, SIZE) == sent for place in (pinned, plain)]
    call("cudaMemset", memory, 7, size)
    call("cudaMemcpy", plain, memory, size, FROM_DEVICE)
    same.append(plain.raw == b"\x07" * SIZE)
    call("cudaEventDestroy", event)
    call("cudaStreamDestroy", stream)
    call("cudaFreeHost", pinned)
    call("cudaFree", memory)
    print(f"{SIZE} bytes there and back: {'as they were' if all(same) else 'not as they were'}")
    return int(not all(same))


if __name__ == "__main__":
    sys.exit(main())
