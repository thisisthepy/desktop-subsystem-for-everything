# SPDX-License-Identifier: Apache-2.0
"""The licences of the sources that the files of this folder are made from, for whoever is given the
files: for each source the text its repository has, and the notices that single files of it carry.
Much of Apple's C library, for one, is from the BSDs, and each such file has its own.

    licences.py <source's folder> <file to write>
                                        those of one source alone, such as the kernel's
"""

import pathlib
import re
import sys

# A repository's own text, by the start of its name.
TEXTS = ("apple_license", "license", "licence", "copying", "notice")
CODE = (".c", ".h", ".s", ".S", ".cpp", ".mm", ".m", ".x", ".inc", ".hpp", ".modulemap", "")
BLOCK = re.compile(r"/\*.*?\*/|(?:^[ \t]*//[^\n]*\n)+", re.S | re.M)
# A comment that only says whose the file is, and refers to the repository's text for the rest.
APPLE = "@APPLE_LICENSE_HEADER_START@"


def plain(comment):
    """The words of a comment, one line for each of its lines, without what makes it a comment."""
    lines = [re.sub(r"^[ \t]*(?:/\*+|\*+/|\*|//+)?[ \t]?", "", line).removesuffix("*/").rstrip()
             for line in comment.strip().splitlines()]
    return "\n".join(lines).strip()


def notices(folder):
    """The comments in the files under `folder` that give a licence, each once, with its files."""
    found = {}
    for path in sorted(folder.rglob("*")):
        inside = path.relative_to(folder)
        if ".git" in inside.parts or path.is_symlink() or not path.is_file() or path.suffix not in CODE:
            continue
        text = path.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n")
        for comment in BLOCK.findall(text):
            low = comment.lower()
            if "copyright" in low and ("permi" in low or "licen" in low) and APPLE not in comment:
                found.setdefault(plain(comment), []).append(str(inside).replace("\\", "/"))
    return found


def text_of(name, folder):
    """All of one source's licences, or nothing when it names none."""
    parts = [path.read_text(encoding="utf-8", errors="replace").strip()
             for path in sorted(folder.iterdir())
             if path.is_file() and path.name.lower().startswith(TEXTS)]
    for notice, files in notices(folder).items():
        more = f" and {len(files) - 3} more" if len(files) > 3 else ""
        parts.append(f"In {', '.join(files[:3])}{more}:\n\n{notice}")
    line = "\n\n" + "=" * 80 + "\n\n"
    return line.join(parts) + "\n" if parts else ""


def write(src, pins, into):
    """Writes <into>/<source>.txt for every source in `src`. Gives back those that name no licence."""
    into.mkdir(parents=True, exist_ok=True)
    unnamed = []
    for folder in sorted(path for path in src.iterdir() if path.is_dir()):
        text = text_of(folder.name, folder)
        if not text:
            unnamed.append(folder.name)
            continue
        url, revision = pins.get(f"{folder.name}_url"), pins.get(f"{folder.name}_revision")
        (into / f"{folder.name}.txt").write_text(
            f"{folder.name}: {url} at commit {revision}\n\n{text}", encoding="utf-8")
    return unnamed


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit("usage: licences.py <source's folder> <file to write>")
    source = pathlib.Path(sys.argv[1])
    told = text_of(source.name, source)
    if not told:
        sys.exit(f"licences.py: {source} names no licence")
    pathlib.Path(sys.argv[2]).write_text(told, encoding="utf-8")
