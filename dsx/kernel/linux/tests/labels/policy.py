# SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
"""policy.py <policy.conf> <out>: compiles the test's SELinux policy with checkpolicy.

The policy needs the capability userspace_initial_context, by which programs from before the policy get
the label of its `sid init`. checkpolicy has no name for it before version 3.7, so it is written into the
compiled policy here: it is bit 8 of the set that follows the header.
"""

import struct
import subprocess
import sys

VERSION = 33
HEADER = 32
NONE = struct.pack("<III", 64, 0, 0)
INITIAL_CONTEXT = struct.pack("<IIIIQ", 64, 64, 1, 0, 1 << 8)

source, out = sys.argv[1:]
subprocess.run(
    ["checkpolicy", "-U", "allow", "-c", str(VERSION), "-o", out, source], check=True
)
with open(out, "rb") as file:
    policy = file.read()
magic, length, name, version = struct.unpack("<II8sI", policy[:20])
if (magic, length, name, version) != (0xF97CFF8C, 8, b"SE Linux", VERSION):
    sys.exit(f"{out} is not a policy of version {VERSION}")
if policy[HEADER : HEADER + len(NONE)] != NONE:
    sys.exit(f"{out} already has capabilities")
with open(out, "wb") as file:
    file.write(policy[:HEADER] + INITIAL_CONTEXT + policy[HEADER + len(NONE) :])
