# Patches

Changes to the libraries this repository's subsystems are built from. Each folder is one library,
with the patches and a `README.md` that names the upstream revision and holds the text with which
the change can be offered upstream. The sources themselves are not here: a script fetches them at a
pinned revision and applies the patches.

| Folder | Library | Used by |
|---|---|---|
| `aemu/`, `gfxstream/` | gfxstream, the renderer of the guest's Vulkan on the host, and what it is built with | `dsx/hal/graphics/renderer/`, `subsystems/dsl/guest/graphics/` |
| `dyld/` | Apple's dyld | `subsystems/dsg/userland/` |
| `Libinfo/` | Apple's Libinfo | `subsystems/dsg/userland/` |
| `mesa/` | Mesa's gfxstream driver, the guest's Vulkan driver | `subsystems/dsl/guest/graphics/` |
| `objc4/` | Apple's Objective-C runtime | `subsystems/dsg/userland/` |
| `xnu-libsyscall/` | `libsyscall` of Apple's XNU, which is the library `libsystem_kernel` | `subsystems/dsg/userland/` |

`aemu/`, `gfxstream/` and `mesa/` are the same as in the repository of Desktop Subsystem for Android,
which the renderer in `dsx/` is built with too, but for the folders `linux/`: those are for a guest
that is no Android. A change to one of the others is made in both repositories.

The patches to XNU's kernel are not here but in `dsx/kernel/xnu/patches/`: a guest's kernel is a part
of the core.

A patch to a file under the Apple Public Source License 2.0 is under that licence, as the file is,
and says so in its first lines. This repository's own files are under the Apache License 2.0.

## What was read in Apple's published sources

Two things have to be known by whoever changes DSG's user space.

**The headers of corecrypto must not be used.** XNU's repository has 89 files of Apple's library
corecrypto: 42 in `EXTERNAL_HEADERS/corecrypto`, 44 in `osfmk/corecrypto` and 3 in
`osfmk/arm64/corecrypto`. All 89 carry Apple's
"Internal Use License": use inside one organization, only to check that Apple's software is secure
and works, and no handing on. In 40 of
them the Apple Public Source License stands beside it, and 49 have only the internal one. So neither
their code nor their headers are built with here, and nothing that was built with them is handed out.
`subsystems/dsg/userland/build.py` takes every folder of that name out of the tree, and stops if a
file that is left carries that licence.

**Some interfaces were worked out and not published.** Apple's sources call a few of Apple's
libraries that were never published: libxpc, the log service, the sandbox, AMFI and corecrypto. The
headers in `subsystems/dsg/userland/include/` were written for this repository from how the published
sources call them. Where a call's meaning is known only by what macOS does, the file says so. Nothing
in them was copied from an SDK, a KDK, Xcode or another project. The project
[minidarwin](https://github.com/microlift/minidarwin) solves some of the same problems, and part of
what it knows was worked out from the files macOS ships. It was read to learn which settings and
which files a library needs. None of its headers and none of its code for user space is used.
