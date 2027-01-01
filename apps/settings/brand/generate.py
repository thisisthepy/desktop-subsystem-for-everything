# /// script
# requires-python = ">=3.10"
# dependencies = ["resvg-py==0.5.0"]
# ///
"""Renders the icons of DSX, DSL, DSW and DSG from the master SVGs in this folder.

    uv run apps/settings/brand/generate.py           # writes every icon where it ships
    uv run apps/settings/brand/generate.py --check   # fails where a file is not what the masters give

Each product has one drawing per host, as each host has its own manner: `<name>.svg` for Windows from
32 px up, `<name>-small*.svg` for its small sizes, `<name>-macos.svg` and `<name>-linux.svg`. The README's
logos are the drawings for Windows. `<name>-tray-*.svg` are the one-coloured pictures of the tray, which
no program shows yet.
"""
import struct
import sys
from pathlib import Path

BRAND = Path(__file__).resolve().parent
ROOT = BRAND.parents[2]
SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]
SMALL_MAX = 24
MACOS_SIZE = 1024
# Where a product's logo.ico and logo.png go.
WINDOWS = {
    "dsx": ("apps/settings/windows/DsxSettings/Assets/logo.ico", "apps/settings/windows/DsxSettings/Assets/logo.png"),
    "dsl": ("subsystems/dsl/host/packaging/windows/setup-ui/assets/logo.ico",
            "subsystems/dsl/host/packaging/windows/setup-ui/assets/logo.png"),
    "dsw": ("subsystems/dsw/host/packaging/windows/resources/logo.ico",
            "subsystems/dsw/host/packaging/windows/setup-ui/logo.png"),
    "dsg": ("subsystems/dsg/host/packaging/windows/resources/logo.ico",
            "subsystems/dsg/host/packaging/windows/setup-ui/logo.png"),
}


def master(name):
    return (BRAND / f"{name}.svg").read_text(encoding="utf-8")


def render(svg, size):
    import resvg_py

    png = bytes(resvg_py.svg_to_bytes(svg_string=svg, width=size, height=size))
    if struct.unpack(">II", png[16:24]) != (size, size):
        raise SystemExit(f"rendering at {size} px gave another size")
    return png


def drawing(name, size):
    """The drawing for Windows at `size`: the small ones are drawn on their own grid."""
    if size > SMALL_MAX:
        return master(name)
    grid = f"{name}-small-{16 if size == 16 else 24}"
    return master(grid if (BRAND / f"{grid}.svg").is_file() else f"{name}-small")


def ico(images):
    """An .ico file of PNG entries, one per (size, png)."""
    offset, entries = 6 + 16 * len(images), b""
    for size, data in images:
        entries += struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
    return struct.pack("<HHH", 0, 1, len(images)) + entries + b"".join(data for _, data in images)


def files():
    for name, (icon, picture) in WINDOWS.items():
        images = [(size, render(drawing(name, size), size)) for size in SIZES]
        yield icon, ico(images)
        yield picture, images[-1][1]
        yield f".github/assets/{name}-logo.svg", master(name).encode()
    yield "apps/settings/linux/data/io.github.thisisthepy.DSX.Settings.svg", master("dsx-linux").encode()
    yield "apps/settings/macos/packaging/logo.png", render(master("dsx-macos"), MACOS_SIZE)


def main(argv):
    if argv not in ([], ["--check"]):
        raise SystemExit("usage: generate.py [--check]")
    other = []
    for path, data in files():
        target = ROOT / path
        if not argv:
            target.write_bytes(data)
        # A checkout on Windows may have a text file with its other line ends.
        elif not target.is_file() or target.read_bytes().replace(b"\r\n", b"\n") != data.replace(b"\r\n", b"\n"):
            other.append(path)
    if other:
        raise SystemExit("not what the masters give, run generate.py: " + ", ".join(other))


if __name__ == "__main__":
    main(sys.argv[1:])
