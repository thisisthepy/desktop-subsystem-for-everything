# /// script
# requires-python = ">=3.11"
# ///
"""Makes src/names.ext4, the empty file system in which a distribution's files have their names.

Usage: uv run subsystems/dsl/guest/init/make-names.py [<mke2fs>]

It is what e2fsprogs' mke2fs (1.46 or later) writes on a blank disk, as the places that are not zeros:
each has its first byte (u32) and its length (u16), both little-endian, and then its bytes.

Its UUID and the seed of its hashes are zeros but for the bits that every UUID has. The guest's first
program gives each disk its own, which the feature metadata_csum_seed allows without any other sum
being made anew.
"""

import os
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

BLOCK = 4096
# As the host makes the disk (host/core/src/data_files.rs).
BLOCKS = (256 << 20) // BLOCK
NOBODY = "00000000-0000-4000-8000-000000000000"
CONFIG = """\
[defaults]
\tbase_features = sparse_super,large_file,filetype,resize_inode,dir_index,ext_attr
\tdefault_mntopts = acl,user_xattr
\tenable_periodic_fsck = 0
\tblocksize = 4096
\tinode_size = 256
\tinode_ratio = 16384
[fs_types]
\text4 = {
\t\tfeatures = has_journal,extent,huge_file,flex_bg,metadata_csum,metadata_csum_seed,64bit,dir_nlink,extra_isize
\t}
"""


def parts(disk):
    """The places that are not zeros. A few zeros between two are kept with them."""
    found = []
    for at in range(0, len(disk), BLOCK):
        block = disk[at:at + BLOCK]
        if not any(block):
            continue
        begin = None
        for place in range(BLOCK + 1):
            is_set = place < BLOCK and block[place]
            if is_set:
                begin = place if begin is None else begin
                end = place + 1
            elif begin is not None and (place == BLOCK or place - end >= 6):
                found.append((at + begin, block[begin:end]))
                begin = None
    return found


def main():
    mke2fs = sys.argv[1] if len(sys.argv) > 1 else "mke2fs"
    with tempfile.TemporaryDirectory() as folder:
        disk, config = Path(folder) / "disk", Path(folder) / "mke2fs.conf"
        config.write_text(CONFIG, encoding="ascii", newline="\n")
        subprocess.run(
            [mke2fs, "-F", "-q", "-t", "ext4", "-b", str(BLOCK),
             # Every block may be a file's inode, as no file has its contents there. Nothing is kept
             # back for root, and the journal stays small.
             "-i", "4096", "-m", "0", "-J", "size=64",
             "-E", f"lazy_itable_init=1,lazy_journal_init=1,nodiscard,hash_seed={NOBODY}",
             "-U", NOBODY, str(disk), str(BLOCKS)],
            check=True, env={**os.environ, "MKE2FS_CONFIG": str(config)},
        )
        found = parts(disk.read_bytes())
    to = Path(__file__).resolve().parent / "src" / "names.ext4"
    to.write_bytes(b"".join(struct.pack("<IH", at, len(own)) + own for at, own in found))
    print(f"wrote {to.name}: {len(found)} places, {to.stat().st_size} bytes")


if __name__ == "__main__":
    main()
