"""What PyTorch as published computes on the GPU, beside the processor, and how long calls take.

    uv run --no-project --with torch==2.16.0 --with numpy python check_torch.py

Each check is a line that begins with `ok` or `WRONG`, and each time one that begins with `time`.
`cuda-check.ps1` runs it on DSL and on WSL2 and puts the two beside each other. It ends with 0 when
nothing is wrong.
"""

import statistics
import sys
import time

import torch
from torch import nn
from torch.nn import functional

WRONG = 0


def line(good, what, more=""):
    global WRONG
    WRONG += not good
    print("ok   " if good else "WRONG", what, f"({more})" if more else "", flush=True)


def check(what, run):
    """`run` gives whether it was right and what there is to say of it."""
    try:
        good, more = run()
        line(good, what, more)
    except Exception as why:  # noqa: BLE001: whatever the library says is what is looked for
        line(False, what, f"{type(why).__name__}: {why}"[:400])


def apart(one, other):
    one, other = one.detach().cpu(), other.detach().cpu()
    return float((one - other).abs().max() / other.abs().max().clamp(min=1e-20))


def alike(what, run, *given, most=2e-4):
    """The same work on both, of the same numbers."""

    def both():
        here = run(*given)
        there = run(*(one.cuda() for one in given))
        far = apart(there, here)
        return far < most, f"off by {far:.1e} at most"

    check(what, both)


def layer(what, module, given, most=2e-3):
    """A layer's result and every gradient, on both."""

    def both():
        results = []
        for device in ("cpu", "cuda"):
            here = module.to(device)
            here.zero_grad()
            entry = given.detach().to(device).requires_grad_()
            made = here(entry)
            made = made[0] if isinstance(made, tuple) else made
            weights = torch.linspace(0, 1, made.numel(), device=device, dtype=made.dtype)
            (made * weights.view_as(made)).sum().backward()
            gradients = [one.grad.detach().cpu().clone() for one in here.parameters()]
            results.append([made.detach().cpu(), entry.grad.cpu(), *gradients])
        far = max(apart(there, here) for here, there in zip(*results))
        return far < most, f"off by {far:.1e} at most in {len(results[0])} results and gradients"

    check(what, both)


def solutions():
    """What is of cuSOLVER and cuSPARSE, whose results are not one: they are looked at by what they are."""
    system = torch.randn(40, 40, dtype=torch.float64) + 8 * torch.eye(40, dtype=torch.float64)
    entry = torch.randn(40, 3, dtype=torch.float64)
    whole = system @ system.T

    def whether(left, right):
        far = apart(left, right)
        return far < 1e-9, f"off by {far:.1e} at most"

    there = system.cuda()
    check("a system of equations", lambda: whether(system @ torch.linalg.solve(there, entry.cuda()).cpu(), entry))
    check("Cholesky's", lambda: whether((made := torch.linalg.cholesky(whole.cuda()).cpu()) @ made.T, whole))

    def orthogonal():
        first, second = torch.linalg.qr(there)
        return whether((first @ second).cpu(), system)

    def values():
        first, middle, second = torch.linalg.svd(there)
        return whether((first @ torch.diag(middle) @ second).cpu(), system)

    def symmetric():
        found, vectors = torch.linalg.eigh(whole.cuda())
        return whether((vectors @ torch.diag(found) @ vectors.T).cpu(), whole)

    check("an orthogonal one (QR)", orthogonal)
    check("its singular values", values)
    check("the values of a symmetric one", symmetric)
    dense = torch.randn(60, 60) * (torch.rand(60, 60) < 0.1)
    alike("a sparse product", lambda one, other: one.to_sparse_csr() @ other, dense, torch.randn(60, 5))
    alike("a sparse product of two", lambda one: (one.to_sparse_csr() @ one.to_sparse_csr()).to_dense(), dense)


def full():
    """A device without room says so, and the program goes on."""
    _, total = torch.cuda.mem_get_info()
    try:
        torch.empty(total * 64, dtype=torch.uint8, device="cuda")
        return False, "there was room for 64 times the device"
    except torch.cuda.OutOfMemoryError as why:
        return bool((torch.ones(4, device="cuda") == 1).all()), str(why).split(". ")[0]


class Block(nn.Module):
    def __init__(self, before, after, stride):
        super().__init__()
        self.path = nn.Sequential(
            nn.Conv2d(before, after, 3, stride, 1, bias=False),
            nn.BatchNorm2d(after),
            nn.ReLU(),
            nn.Conv2d(after, after, 3, 1, 1, bias=False),
            nn.BatchNorm2d(after),
        )
        self.short = nn.Conv2d(before, after, 1, stride, bias=False)

    def forward(self, pictures):
        return functional.relu(self.path(pictures) + self.short(pictures))


def network(width):
    return nn.Sequential(
        Block(3, width, 1),
        Block(width, width * 2, 2),
        Block(width * 2, width * 4, 2),
        nn.AdaptiveAvgPool2d(1),
        nn.Flatten(),
        nn.Linear(width * 4, 10),
    )


def losses(device, steps=8):
    torch.manual_seed(3)
    model = network(8).to(device)
    optimiser = torch.optim.SGD(model.parameters(), 0.05, momentum=0.9)
    torch.manual_seed(4)
    classes = torch.randint(0, 10, (32,))
    pictures = torch.randn(32, 3, 32, 32) + classes.view(-1, 1, 1, 1) / 5
    pictures, classes = pictures.to(device), classes.to(device)
    all_of_them = []
    for _ in range(steps):
        loss = functional.cross_entropy(model(pictures), classes)
        optimiser.zero_grad()
        loss.backward()
        optimiser.step()
        all_of_them.append(loss.item())
    return all_of_them


def learns():
    here, there = losses("cpu"), losses("cuda")
    far = max(abs(one - other) / abs(one) for one, other in zip(here, there))
    more = f"loss {there[0]:.4f} to {there[-1]:.4f}, off by {far:.1e} at most from the processor's"
    return far < 1e-2 and there[-1] < there[0] * 0.8, more


def took(what, run, times, until_done=True, rounds=7):
    """The middle of some rounds, in microseconds."""
    for _ in range(5):
        run()
    all_of_them = []
    for _ in range(rounds):
        torch.cuda.synchronize()
        began = time.perf_counter()
        for _ in range(times):
            run()
        if until_done:
            torch.cuda.synchronize()
        all_of_them.append((time.perf_counter() - began) / times * 1e6)
    print(f"time  {what}: {statistics.median(all_of_them):.1f} us", flush=True)


def times():
    one, other = (torch.randn(64, 64, device="cuda") for _ in range(2))
    into = torch.empty_like(one)
    took("a 64x64 product until the call returns", lambda: torch.mm(one, other, out=into), 1000, False)
    took("an addition until the call returns", lambda: one.add_(1), 1000, False)
    small = nn.Conv2d(8, 8, 3, padding=1).cuda()
    picture = torch.randn(1, 8, 16, 16, device="cuda")
    with torch.no_grad():
        took("a small convolution until the call returns", lambda: small(picture), 1000, False)
    large = [torch.randn(4096, 4096, device="cuda") for _ in range(2)]
    took("a 4096x4096 product until it is done", lambda: large[0] @ large[1], 10)
    pinned = torch.empty(64 << 20, dtype=torch.uint8).pin_memory()
    device = torch.empty_like(pinned, device="cuda")
    took("64 MiB to the device until they are there", lambda: device.copy_(pinned, non_blocking=True), 10)
    for width, count in ((8, 32), (64, 128)):
        model = network(width).cuda()
        optimiser = torch.optim.AdamW(model.parameters(), 1e-3)
        pictures = torch.randn(count, 3, 32, 32, device="cuda")
        classes = torch.randint(0, 10, (count,), device="cuda")

        def step(model=model, optimiser=optimiser, pictures=pictures, classes=classes):
            optimiser.zero_grad()
            functional.cross_entropy(model(pictures), classes).backward()
            optimiser.step()

        took(f"a training step of {count} pictures, {width} channels", step, 10)


def main():
    began = time.perf_counter()
    count = torch.cuda.device_count()
    line(torch.cuda.is_available() and count > 0, "PyTorch finds the device", f"{count} of them")
    if not count:
        return 1
    print(f"about PyTorch {torch.__version__}, CUDA {torch.version.cuda}, cuDNN {torch.backends.cudnn.version()}, "
          f"{torch.cuda.get_device_name(0)}")
    check("the first kernel", lambda: ((made := (torch.ones(3).cuda() + 1).tolist()) == [2, 2, 2], str(made)))
    print(f"time  the first kernel, with what is fetched and opened: {(time.perf_counter() - began) * 1e6:.1f} us")
    torch.manual_seed(1)
    pictures = torch.randn(4, 8, 20, 24)
    alike("a product", torch.matmul, torch.randn(300, 260), torch.randn(260, 200))
    alike("one of complex numbers", torch.matmul, torch.randn(30, 26, dtype=torch.complex128),
          torch.randn(26, 20, dtype=torch.complex128), most=1e-12)
    alike("a batch of products", torch.bmm, torch.randn(16, 64, 48), torch.randn(16, 48, 32))
    alike("a transform", lambda one: torch.view_as_real(torch.fft.fft2(one)), torch.randn(3, 48, 60))
    alike("a transform and back", lambda one: torch.fft.irfft(torch.fft.rfft(one)), torch.randn(5, 128))
    alike("a sort", lambda one: one.sort().values, torch.randn(100000))
    layer("a convolution", nn.Conv2d(8, 16, 3, stride=2, padding=1), pictures)
    layer("one for each channel", nn.Conv2d(8, 8, 3, padding=1, groups=8), pictures)
    layer("one that makes pictures larger", nn.ConvTranspose2d(8, 4, 4, stride=2, padding=1), pictures)
    layer("a normalisation", nn.BatchNorm2d(8, track_running_stats=False), pictures)
    layer("a network with a memory", nn.LSTM(8, 16, num_layers=2), torch.randn(12, 3, 8))
    layer("attention", nn.TransformerEncoderLayer(32, 4, 64, dropout=0, batch_first=True), torch.randn(2, 10, 32))
    solutions()
    check("a device without room", full)
    check("a small model learns as on the processor", learns)
    times()
    print("wrong:", WRONG)
    return int(WRONG > 0)


if __name__ == "__main__":
    sys.exit(main())
