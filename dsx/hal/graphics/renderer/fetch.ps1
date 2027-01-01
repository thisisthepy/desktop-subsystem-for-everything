# Fetches the pinned gfxstream source and host build dependencies on Windows.
param(
    [string]$ScratchDir = "$PSScriptRoot/../../../../.scratch"
)

$ErrorActionPreference = "Stop"

$ScratchPath = (Resolve-Path -Path $ScratchDir -ErrorAction SilentlyContinue)
if (-not $ScratchPath) {
    New-Item -ItemType Directory -Path $ScratchDir -Force | Out-Null
    $ScratchPath = (Resolve-Path -Path $ScratchDir).Path
} else {
    $ScratchPath = $ScratchPath.Path
}

# The repository root: this script is in dsx/hal/graphics/renderer.
$RepoRoot = (Resolve-Path "$PSScriptRoot/../../../..").Path
$GfxstreamDir = Join-Path $ScratchPath "gfxstream"
$AemuDir = Join-Path $ScratchPath "aemu"
$AngleDir = Join-Path $ScratchPath "angle"

$GfxstreamRevision = "d047a57228332d995d36600792fa9ccc26cf8ae6"
$AemuRevision = "3ff20aed307f55bc4ae865373d07bf76c9efa43c"

# 1. Fetch gfxstream. A new checkout fetches the pinned commit alone: no build reads the
# history, and all of it took a minute or more to download on every CI run.
$GfxstreamDepth = @()
if (-not (Test-Path "$GfxstreamDir/.git")) {
    Write-Host "Fetching gfxstream..."
    git init -q $GfxstreamDir
    git -C $GfxstreamDir remote add origin https://android.googlesource.com/platform/hardware/google/gfxstream
    $GfxstreamDepth = @("--depth", "1")
}
git -C $GfxstreamDir fetch @GfxstreamDepth --no-tags origin $GfxstreamRevision
git -C $GfxstreamDir checkout --detach $GfxstreamRevision
git -C $GfxstreamDir reset --hard $GfxstreamRevision
git -C $GfxstreamDir clean -fdx

# Apply the checked-in gfxstream patches. 0002, 0003 and 0008 patch Mesa for the guest and do not
# belong to this tree. The host renderer cannot build without 0004, and without 0005 it
# aborts when two guest processes create one shared ColorBuffer and refuses more than
# eleven task windows. Without 0006 a Vulkan call naming an image, buffer or memory the
# host does not have reaches the GPU driver or aborts, and takes the renderer down with
# every app on it. Without 0007 the renderer cannot be asked for the GPU that drives the
# display. Without 0009 every ColorBuffer the guest destroys waits, under the renderer's
# locks, for all GPU work on the queue to finish, and the guest's buffer allocations queue
# up behind it for seconds while a window is resized. Without 0011 the renderer's
# spin-wait has no processor hint on ARM64, and the lavapipe test driver is looked for under
# its x86_64 name. Without 0012 a host with no usable Vulkan driver crashes the renderer
# while it falls back from Vulkan. Without 0013 the renderer on macOS never enables
# Vulkan portability, so the loader hides MoltenVK and Vulkan does not start. Without 0014
# a renderer that asks for Vulkan only and cannot start it crashes instead of failing. Without 0015
# a GPU reset, or one guest's command the renderer cannot carry out, ends the window manager and
# every window with it; with it the guest's calls get VK_ERROR_DEVICE_LOST, the renderer makes
# its device again, and a bad command ends only that guest's stream. Without 0016 a fence or
# semaphore whose work finished but sat in a device's garbage for five seconds, because nothing
# used that device meanwhile, is leaked and logged as pending for a negative time. Without 0017
# every first use of a gralloc buffer is logged as an error, since each guest process opens a
# shared ColorBuffer before it knows whether another made it. Without 0018 an image release the
# GPU has not finished in three seconds hands its still pending fence back to the pool, the
# next release resets it and submits with it again while the GPU may still signal it, and
# nothing checks the renderer's device. Without 0019 a YUV gralloc buffer a guest CPU writes (a
# video decoder's pictures, a camera's frames) gets an RGBA ColorBuffer the guest cannot copy
# its planes into, so videos show their sound and a green picture. Without 0020 every read back
# of host-visible memory sends all of it, changed or not: the guest reads its mapped memory back
# at each fence, so every frame of every app waited for tens of megabytes to cross the socket.
# Without 0021 the renderer makes its lost device again while holding its lock, so every guest
# call that touches a ColorBuffer waits for the GPU to come back from its reset (13 s on an
# Intel Arc), and the guest ends the app whose input went unanswered. Without 0022 a ColorBuffer
# read back or written whole is one GPU job however large the window, 2880x2048 and more for a
# window maximized on a 200% monitor. Without 0023 the renderer's memory count follows neither the
# device it makes again after a GPU reset nor any guest's device, so after a reset it reads 0.
# Without 0024 a fence or semaphore whose operation never looked finished (its fence reset by the
# guest before it was polled) is leaked, and a device destroyed with such garbage leaks it too.
# Without 0025 the images and memory of destroyed ColorBuffers wait for the next ColorBuffer to be
# made or destroyed, so those of the window that closed last stay. Without 0026 the renderer holds a
# 128 MiB host-visible staging buffer from the start, whether or not a copy ever needs it. Without
# 0027 each render thread's read buffer stays twice the largest batch its guest thread ever sent.
# Without 0028 its Vulkan reply buffer stays twice the largest reply it ever sent. Without 0029 a
# ColorBuffer asked for while the device is being made again after a GPU reset ends the guest's
# stream as a fatal error, instead of failing that one call. Without 0030 the upload of what a
# guest CPU wrote (a video's pictures) is not ordered with its layout transitions or with an
# earlier frame still sampling the image, and the rows copied first show blocks of other data.
# Without 0031 that upload never releases the image to the guest, which reads it through an image
# of its own: on a GPU that compresses what a copy writes (Intel Arc) a video's pictures show
# rows of green, purple and yellow blocks where they are flat.
# Without 0032 a YUV ColorBuffer is optimal, and so is the guest's image of it: such a driver may
# keep the copied planes compressed, and the guest's image still shows blocks of light purple and
# yellow-green in a video's flat areas. Without 0033 a guest's synchronization2 barrier keeps the
# foreign queue family, and the ColorBuffer it takes or gives back is not recorded. Without 0034
# the ColorBuffers a guest closed last (a whole video's, closed within one second) stay until
# another ColorBuffer is closed, which with one still app open never comes. Without 0035 an RGB
# ColorBuffer is optimal on Intel's Gen9 to Gen11 GPUs, whose last driver keeps an app's fast
# clears in the app's own image: every window shows its new frame over parts of earlier frames.
# Without 0036 a GLES app (through ANGLE) is offered no ASTC on a GPU that lacks it (NVIDIA and
# AMD desktop GPUs, Intel Arc), even though the renderer decodes ASTC on the GPU for Vulkan apps
# there, and the log does not say whether ASTC is native, decoded on the GPU or unavailable.
# Without 0037 every byte of a guest's host-visible memory and of a gralloc buffer's CPU upload
# or read back crosses the stream, even where the service shares graphics memory with the guest.
# Without 0038 the renderer does not compile with GCC 15 (Ubuntu 26.04): four headers use
# uint32_t and friends but leave <cstdint> to what libstdc++'s <memory>, <string> or
# <functional> used to include, and GCC 15's no longer do.
# Without 0039 the renderer does not start on a driver that lists dma-buf export but refuses
# a dma-buf allocation, as lavapipe does without /dev/udmabuf: it now exports an opaque fd.
# Without 0040 the compositor cannot sample a YUV ColorBuffer, so SurfaceFlinger draws every
# video into a client target the size of the display.
# Without 0041 a memory report cannot list the ColorBuffers: which guest process made each,
# which hold it open, and which is a task window's current frame.
# Without 0042 a guest allocation that imports a ColorBuffer the renderer does not know (an
# app that outlived a renderer restart) ends the guest's whole stream instead of failing.
# Without 0043 every buffer a guest makes an image of fails to import on macOS, because MoltenVK
# refuses to bind the guest's image to memory dedicated to the ColorBuffer's own image.
# Without 0044 a buffer the last guest left behind is opened under a new buffer's number, at
# the old size, and a window stays black.
# Without 0045 a video layer whose ColorBuffer holds no finished upload is composed, and its
# zeros show as a solid green frame.
# Without 0046 a composition may write a ColorBuffer the presentation is still copying into a
# task window, so the hwcomposer keeps two ColorBuffers of the task's size for every task.
# Without 0047 every window buffer a guest app draws into keeps a mapped staging buffer of its
# own size that nothing reads, since a Vulkan-only renderer never copies a window image back.
# Without 0048 the renderer's list of the guests' allocations cannot say why host-visible memory
# was not taken from the graphics memory shared with the guest, and two of those reasons are
# never logged.
# Without 0049 the renderer cannot hand back what its command pool grew to, so after an app
# closes while other windows stay open, that memory stays.
# Without 0050 the renderer cannot tell whether its trim still has something to wait for, so it
# would have to look every second for as long as it runs, the guest dozing or not.
# Without 0051 the guest sees every memory heap over 2 GiB as 2 GiB, and a game's allocator runs
# out of memory the GPU still has.
# Without 0052 a driver that reports every device-local type host visible leaves the guest no type
# an app need not map, and every image lands in host-visible memory.
# Without 0053 every call a guest waits on wakes three renderer threads in turn, and its bytes are
# copied between them, where the render thread could read and answer the guest itself.
# Without 0054 the guest cannot tell which grants of the shared graphics memory are coherent, and
# sends every flush and invalidate of them to wait for an answer that does nothing.
# Without 0055 a driver that imports host memory into fewer types than it has (Qualcomm's Adreno)
# keeps every buffer of a guest that maps the shared graphics memory to those types, and ANGLE
# finds no type it can allocate a buffer from.
# Without 0056 a driver that refuses a ColorBuffer format with its create flags or its external
# memory handle type leaves the renderer no format, and it stops itself at every start.
# Without 0057 a renderer whose instance has no device UUID (Dozen) shows a guest no device, and
# ANGLE fails every display.
# Without 0058 a guest that asks whether a hardware buffer format is supported without asking
# for its external memory properties, as Android's swapchain does, ends the renderer on Dozen,
# which writes those properties through a null pointer.
# Without 0059 a read of a ColorBuffer that found nothing to read answers as if it read, and the
# guest copies untouched memory, zeros, into the buffer a CPU reads.
# Without 0060 the host does not learn where a composed frame differs from the one before it,
# and the desktop's compositor is told the whole window changed on every frame.
# Without 0061 the host does not learn which guest processes still have a ColorBuffer, and an idle
# renderer that ends leaves the pictures of the apps that go on empty.
# Without 0062 a render thread whose guest process never sends the number it waits for keeps a
# whole core busy for ever, and what any guest process leaves behind is not freed any more.
# Without 0063 the renderer makes no display for a task's frames that hold no secure layer, and
# the window of every such task stays empty.
# Without 0064 a guest that calls a function the host's driver lacks ends the renderer, and the
# pictures of every app go with it.
# Without 0065 dsx_gfx_serve_app_stream serves an app as dsx_gfx_serve_stream does.
# Without 0066 a frame that an app presents as its render pass left it is read as an image without
# content, which some GPUs' drivers then take from it.
# Without 0067 the images an app draws into have memory of their own on Dozen, and its windows stay
# black.
# A patch that does not apply stops the fetch.
$PatchDir = Join-Path $RepoRoot "patches/gfxstream"
$Patches = @(Get-ChildItem -Path $PatchDir -Filter "0001-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0004-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0005-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0006-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0007-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0009-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0010-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0011-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0012-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0013-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0014-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0015-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0016-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0017-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0018-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0019-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0020-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0021-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0022-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0023-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0024-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0025-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0026-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0027-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0028-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0029-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0030-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0031-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0032-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0033-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0034-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0035-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0036-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0037-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0038-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0039-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0040-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0041-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0042-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0043-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0044-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0045-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0046-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0047-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0048-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0049-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0050-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0051-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0052-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0053-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0054-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0055-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0056-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0057-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0058-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0059-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0060-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0061-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0062-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0063-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0064-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0065-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0066-*.patch") +
    @(Get-ChildItem -Path $PatchDir -Filter "0067-*.patch")
foreach ($Patch in $Patches) {
    Write-Host "Applying patch: $($Patch.Name)"
    git -C $GfxstreamDir apply --recount $Patch.FullName
    if ($LASTEXITCODE -ne 0) {
        throw "patch $($Patch.Name) does not apply to gfxstream $GfxstreamRevision"
    }
}

# 2. Fetch aemu
$AemuDepth = @()
if (-not (Test-Path "$AemuDir/.git")) {
    Write-Host "Fetching aemu..."
    git init -q $AemuDir
    git -C $AemuDir remote add origin https://android.googlesource.com/platform/hardware/google/aemu
    $AemuDepth = @("--depth", "1")
}
git -C $AemuDir fetch @AemuDepth --no-tags origin $AemuRevision
git -C $AemuDir checkout --detach $AemuRevision
git -C $AemuDir reset --hard $AemuRevision
git -C $AemuDir clean -fdx

# Apply the checked-in aemu patches (patches/aemu). Without 0001 aemu does not compile for
# ARM64 Windows: it calls the x86-only _mm_pause there. Without 0002 every fatal error ends the
# process; with it one on a thread that serves a guest ends only what that thread serves.
foreach ($Patch in @(Get-ChildItem -Path (Join-Path $RepoRoot "patches/aemu") -Filter "*.patch" | Sort-Object Name)) {
    Write-Host "Applying aemu patch: $($Patch.Name)"
    git -C $AemuDir apply --recount $Patch.FullName
    if ($LASTEXITCODE -ne 0) {
        throw "patch aemu/$($Patch.Name) does not apply to aemu $AemuRevision"
    }
}

# 3. Fetch angle (sparse include only)
if (-not (Test-Path "$AngleDir/.git")) {
    Write-Host "Cloning angle (include only)..."
    git clone --depth=1 --filter=blob:none --sparse https://android.googlesource.com/platform/external/angle $AngleDir
}
git -C $AngleDir sparse-checkout set include

Write-Host "All host dependencies fetched successfully in $ScratchPath."
