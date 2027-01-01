# Mesa patches

DSA's patches to Mesa's gfxstream Vulkan driver, the guest's Vulkan driver (`vulkan.ranchu`).

- Upstream: https://android.googlesource.com/platform/external/mesa3d (Android's copy of
  https://gitlab.freedesktop.org/mesa/mesa)
- Revision the patches apply to: `224e91e39836d3ca31f80df2e0379e55c70574f8`
- `0002-*.patch`, `0003-*.patch`, `0008-*.patch`: part of the numbered series in
  `../gfxstream/`, applied first: the Hyper-V socket transport and gralloc, host-visible memory
  without shared memory, and a guest without a virtio-gpu device.
- `guest/`: the guest driver's own series, applied after them in number order.

- `linux/`: for the driver of a distribution of Linux, after `guest/`: the build with what DSL has
  beside it (`subsystems/dsl/guest/graphics/hosted/`), a present whose fence goes into its buffer,
  the render node of the guest that is the host's GPU, and images of a swapchain laid out as the host's
  ColorBuffers are, on a driver that shares memory, in every format the compositor takes, and the null
  descriptors that Mesa's OpenGL over Vulkan needs.

- `codegen/`: for the generator of gfxstream's sources, which is in Mesa. No build applies it: it
  makes the tables that `../gfxstream/0064-*.patch` holds the result of, for whoever generates
  them again (`src/gfxstream/codegen/generate-gfxstream-vulkan.sh`).

In the repository of Desktop Subsystem for Android `subsystems/dsa/graphics/fetch.sh` fetches the
revision above into `.scratch/` and applies the patches but `linux/`, and the tests beside it check
what each patch must hold. Here `subsystems/dsl/guest/graphics/driver.sh` does so with all of them.

## Upstream merge request

Mesa takes changes as GitLab merge requests on gitlab.freedesktop.org. Each commit's title
starts with the component (`gfxstream:`), and the merge request describes the series.

**Title:** gfxstream: Run the guest driver over a Hyper-V socket and share host-visible memory

**Body:**

```
This series lets the gfxstream Vulkan driver run in a guest that reaches
its renderer over a Hyper-V socket (vsock) instead of a virtio-gpu
device, as a desktop embedder of the renderer does.

- gfxstream: Add a Hyper-V socket transport and gralloc for it
- gfxstream: Keep host-visible memory in step without shared memory,
  and map the memory the host shares when it does
- gfxstream: Work without a virtio-gpu device
- gfxstream: Read the GPU's drawing back for the CPU, and copy up only
  what a CPU wrote and only what the device changed
- gfxstream: Report a dropped renderer stream as a lost device, and open
  every buffer again with a renderer that started again
- gfxstream: Take a sequence number only in the stream's own generation,
  so a thread that has not noticed the renderer went cannot take one of
  the new count into the dead connection
- gfxstream: Report a lost device on a thread that has no connection to
  the renderer, or one to a renderer that does not know the process
- gfxstream: Send what a thread's stream holds and close it when the
  thread ends, after everything else of the thread
- gfxstream: Answer the Android loader's core command lookups and list
  only the device extensions vkCreateDevice takes
- gfxstream: Export a fence as a sync file signalled when the host
  finishes it
- gfxstream: Name the image that a hardware buffer's or a dma-buf's
  memory is for whatever memory type is asked for, since the host may
  have dedicated it to an image
- gfxstream: Name and log the copies and grants of host-visible memory,
  and give large ones back once their copy is done

The existing virtio-gpu and goldfish paths are unchanged.

Tested in Desktop Subsystem for Android's Graphics and Image tests,
with Android 16 and 17 guests (x86_64 and arm64).
```
