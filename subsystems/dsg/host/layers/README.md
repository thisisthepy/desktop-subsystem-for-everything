# Apple's own layers in DSG

DSG's system is made of layers. Each is Galapagos's, and the user may put Apple's own in its place.
This folder is Apple's half: iOS first, then iPadOS and macOS. The plan is GA1 to GA14 in
`PROJECT.md` on `develop`.

Galapagos's layers are another project's work. What the two share is the list of layers, `Layer` in
`src/layer.rs`. Change the list together. Nothing else here has to wait for them.

## What is here

| File | What it does |
|---|---|
| `src/layer.rs` | the layers, their makers, and which of Apple's need each other |
| `src/choices.rs` | what the user chose, and what has to change with it, before it changes |
| `src/consent.rs` | what the user reads and agrees to before a file of Apple's is touched |
| `src/system.rs` | which system of Apple's a folder holds, and whether DSG's kernel is its |
| `src/store.rs` | the files that were taken, and taking them all away again |

`Agreed` cannot be made without the notice and the user's yes. Every function that touches a file of
Apple's takes one. Keep it so.

Nothing uses this package yet, and it has not seen a real iOS. The tests write small files of their
own.

```
cargo test --manifest-path subsystems/dsg/Cargo.toml -p dsg-host-layers
```

## What comes next, in order

1. **GA2:** find out how Apple hands out an iOS image and what in it can be read. Read documents and
   published sources only. The system image is encrypted, and whether its key may be used is a
   question for the owner (Q46). Write no code that decrypts before the answer.
2. **GA4:** find out whether iOS 26.5 has the kernel that `dsx/kernel/xnu/revision` pins.
   `kernels_version` in `src/system.rs` takes the same number for the same kernel, unchecked.
3. **GA3:** until Q46 is answered, a folder or a mounted volume that the user already has is the only
   thing that is opened. Read the APFS volume and dyld's shared cache from there.
4. **GA6:** replace the guess in `Layer::needs` with what the shared cache says.
5. **GA5:** list what Apple's programs ask of a kernel that the published XNU does not answer.

GA7 and later wait for DSG's kernel to run programs on ARM64 (G1), because iOS is ARM64 alone.

## What is never done here

- A file of Apple's in this repository, in a test, in a log or in what is installed.
- A device's identity that is made up, or another device's.
- Code that breaks encryption, or that skips a check of a signature.
- Apple's SDK, Xcode or the Simulator.
- Code from a project whose licence cannot stand beside Apache-2.0.
