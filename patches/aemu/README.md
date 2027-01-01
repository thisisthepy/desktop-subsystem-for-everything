# aemu patches

DSA's patches to aemu, the base library gfxstream's host renderer builds on.

- Upstream: https://android.googlesource.com/platform/hardware/google/aemu
- Revision the patches apply to: `3ff20aed307f55bc4ae865373d07bf76c9efa43c`

`dsx/hal/graphics/renderer/fetch.sh` and `fetch.ps1` fetch the revision above into `.scratch/` and
apply these patches in number order, after the gfxstream patches in `../gfxstream/`.

## Upstream pull request

aemu takes changes through Gerrit on android.googlesource.com, one commit per change, with a
`Bug:` and a `Test:` line.

**Title:** aemu: Build for ARM64 Windows and keep a guest's fatal error to its stream

**Body:**

```
aemu: Build for ARM64 Windows and keep a guest's fatal error to its stream

- Yield without the x86 pause instruction, so the base library builds
  for ARM64 Windows.
- End a guest's stream rather than the host process on a fatal error in
  that guest's commands, so one guest cannot take down the renderer
  that serves the others.
- Shrink a bump pool that grew for one large command once the command
  is done, so one large command does not keep its memory for the
  stream's life.

Bug: none
Test: the renderer built and run by Desktop Subsystem for Android's
      Graphics test on Windows (x64 and ARM64), Linux and macOS hosts
```
