# gfxstream patches

DSA's patches to gfxstream, the Vulkan and OpenGL ES remoting that carries an Android app's
drawing to the host's GPU.

- Upstream: https://android.googlesource.com/platform/hardware/google/gfxstream
- Revision the patches apply to: `d047a57228332d995d36600792fa9ccc26cf8ae6`
- `00NN-*.patch`: the numbered series on the host renderer and the guest's OpenGL ES system
  library. 0002, 0003 and 0008 of the same series patch Mesa's gfxstream driver and are in
  `../mesa/`.
- `guest/`: patches only the guest's build applies, after `0001`.
- `linux/`: after `guest/`, for the driver of a distribution of Linux.

`subsystems/dsa/graphics/fetch.sh` in DSA's repository and `subsystems/dsl/guest/graphics/driver.sh` here
(the guests' builds) and `dsx/hal/graphics/renderer/fetch.sh` and
`fetch.ps1` (the host renderer) fetch the revision above into `.scratch/` and apply these
patches in number order. The tests beside those scripts check what each patch must hold.

## Upstream pull request

gfxstream takes changes through Gerrit on android.googlesource.com, one commit per change, with
a `Bug:` and a `Test:` line. The series is offered as a chain of those commits; the text below
is the message of the chain's first commit and the summary for the reviewers.

**Title:** gfxstream: Add a Hyper-V socket transport and per-window displays for embedders

**Body:**

```
gfxstream: Add a Hyper-V socket transport and per-window displays for embedders

This chain lets an embedder run gfxstream's renderer as a library in a
desktop process and connect guests that reach it over a socket (a
Hyper-V socket on Windows) instead of a virtio-gpu device or a goldfish
pipe.

It adds:
- a Hyper-V socket stream on the guest and on the host, and guest code
  that works without a virtio-gpu device;
- one display per task window and color buffers shared between them, so
  the embedder composes each window on its own;
- an embedder hook to pick the GPU, to reach the Vulkan queue, and to
  wrap every device dispatch table;
- recovery instead of an abort: a lost device is made again, a guest
  command the renderer cannot carry out ends only that guest's stream,
  and a host without a Vulkan driver fails the start with a reason;
- a call of a function that the host's driver lacks, or for a device the
  host does not know, that fails by itself instead of ending the
  renderer through an empty entry of the dispatch table;
- streams of apps that may use the color buffers and Vulkan objects of
  their own process alone, and the color buffers another process gave
  them the key of, where the embedder says which streams are an app's;
- a color buffer read from the layout a render pass left it in, for a
  guest that presents it without a barrier;
- external memory on a driver that has it from Vulkan 1.1 and lists no
  instance extension for it, as Mesa's Dozen;
- a render thread that sleeps, rather than spins, while it waits for a
  guest call's turn, and stops waiting once the guest process has ended;
- memory that is returned to the host: retired resources, device
  garbage, staging buffers and render thread buffers are freed once
  their work is done, and host-visible memory can be shared with the
  guest;
- an optional trailer on a composition request that says where the
  frame changed, which the embedder passes to the desktop's compositor;
- a hook that tells the embedder which guest processes have a color
  buffer open, so it never ends an idle renderer under a picture that
  exists only there;
- MoltenVK and ARM64 Windows builds.

Each commit stands on its own and keeps the existing transports and
the emulator's behaviour unchanged.

Bug: none
Test: the renderer built and run by Desktop Subsystem for Android's
      Graphics and Image tests on Windows, Linux and macOS hosts, with
      Android 16 and 17 guests
```
