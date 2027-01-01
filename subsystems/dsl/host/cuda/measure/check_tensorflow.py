"""What TensorFlow as published computes on the GPU, beside the processor.

    uv run --no-project --with 'tensorflow[and-cuda]==2.22.1' python check_tensorflow.py

Its lines are as those of `check_torch.py`.
"""

import os
import sys
import time

os.environ.setdefault("TF_CPP_MIN_LOG_LEVEL", "1")
os.environ.setdefault("TF_FORCE_GPU_ALLOW_GROWTH", "true")

import numpy  # noqa: E402: TensorFlow reads the environment as it is loaded
import tensorflow  # noqa: E402

WRONG = 0


def line(good, what, more=""):
    global WRONG
    WRONG += not good
    print("ok   " if good else "WRONG", what, f"({more})" if more else "", flush=True)


def alike(what, run, most=1e-3):
    try:
        results = []
        for device in ("/CPU:0", "/GPU:0"):
            with tensorflow.device(device):
                results.append([numpy.asarray(one) for one in run()])
        far = max(float(abs(one - other).max() / max(abs(one).max(), 1e-20)) for one, other in zip(*results))
        line(far < most, what, f"off by {far:.1e} at most")
    except Exception as why:  # noqa: BLE001: whatever the library says is what is looked for
        line(False, what, f"{type(why).__name__}: {why}"[:400])


def layers():
    """A convolution, a pooling and a product, with their gradients."""
    source = numpy.random.default_rng(1)
    pictures = tensorflow.constant(source.normal(size=(4, 20, 24, 8)), tensorflow.float32)
    filters = tensorflow.constant(source.normal(size=(3, 3, 8, 16)), tensorflow.float32)
    weights = tensorflow.constant(source.normal(size=(16, 5)), tensorflow.float32)

    def run():
        with tensorflow.GradientTape() as tape:
            tape.watch([pictures, filters, weights])
            made = tensorflow.nn.conv2d(pictures, filters, 2, "SAME")
            made = tensorflow.nn.max_pool2d(tensorflow.nn.relu(made), 2, 2, "VALID")
            made = tensorflow.reduce_mean(made, (1, 2)) @ weights
            loss = tensorflow.reduce_sum(made**2)
        return [made, *tape.gradient(loss, [pictures, filters, weights])]

    alike("a convolution, a pooling and a product, with their gradients", run)


def learns(compiled):
    """The losses of a small model, whose steps are compiled by XLA or are not."""

    def run():
        keras = tensorflow.keras
        keras.utils.set_random_seed(3)
        source = numpy.random.default_rng(4)
        classes = source.integers(0, 10, 64)
        pictures = source.normal(size=(64, 32, 32, 3)).astype("float32") + classes[:, None, None, None] / 5
        model = keras.Sequential([
            keras.Input((32, 32, 3)),
            keras.layers.Conv2D(8, 3, 2, "same", use_bias=False),
            keras.layers.BatchNormalization(),
            keras.layers.ReLU(),
            keras.layers.Conv2D(16, 3, 2, "same", activation="relu"),
            keras.layers.GlobalAveragePooling2D(),
            keras.layers.Dense(10),
        ])
        loss = keras.losses.SparseCategoricalCrossentropy(from_logits=True)
        model.compile(keras.optimizers.SGD(0.05, 0.9), loss, jit_compile=compiled)
        history = model.fit(pictures, classes, 32, epochs=4, shuffle=False, verbose=0)
        return [numpy.array(history.history["loss"])]

    alike(f"a small model learns as on the processor, {'compiled by XLA' if compiled else 'step by step'}", run, 2e-2)


def main():
    devices = tensorflow.config.list_physical_devices("GPU")
    line(bool(devices), "TensorFlow finds the device", f"{len(devices)} of them")
    if not devices:
        return 1
    build = tensorflow.sysconfig.get_build_info()
    print(f"about TensorFlow {tensorflow.__version__}, CUDA {build.get('cuda_version')}, cuDNN {build.get('cudnn_version')}")
    began = time.perf_counter()
    source = numpy.random.default_rng(2)
    one, other = (source.normal(size=(300, 300)).astype("float32") for _ in range(2))
    alike("a product", lambda: [tensorflow.matmul(one, other)])
    print(f"time  the first product, with what is fetched and opened: {(time.perf_counter() - began) * 1e6:.1f} us")
    alike("a transform", lambda: [tensorflow.math.abs(tensorflow.signal.fft2d(tensorflow.cast(one, tensorflow.complex64)))])
    layers()
    learns(False)
    learns(True)
    print("wrong:", WRONG)
    return int(WRONG > 0)


if __name__ == "__main__":
    sys.exit(main())
