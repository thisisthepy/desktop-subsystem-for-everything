<div align="center">

<img src=".github/assets/dsx-logo.svg" width="112" height="112" alt="DSX logo">

# Desktop Subsystem for Everything

**Apps from other operating systems as real desktop windows: real guest OSes, no VM.**

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE)

**English** · [한국어](docs/locales/README_ko.md)

</div>

> DSX is an independent open-source project. It is not affiliated with, endorsed by or
> sponsored by Microsoft, Apple, Canonical or the Linux Foundation. See
> [Trademarks](#trademarks).

## What it is

DSX runs another operating system's apps on your desktop, each in its own host window,
with that system's real kernel and real libraries underneath. It sits between a hypervisor
and a compatibility layer: it is not a virtual machine, and it does not reimplement the
guest the way Wine does.

DSX is at its first pre-release, [v0.0.1](https://github.com/thisisthepy/desktop-subsystem-for-everything/releases/tag/v0.0.1).
DSL runs Linux apps. DSW and DSG run no app yet: their installers are there to look at, and
`dsw-kernel` and `dsg-kernel` start their kernels in a terminal.

## Guests

<table>
  <tr>
    <td align="center"><img src=".github/assets/dsl-logo.svg" width="80" height="80" alt="DSL logo"><br><b>DSL</b><br>Desktop Subsystem for Linux<br><sub>Linux&nbsp;distributions,&nbsp;Ubuntu&nbsp;by&nbsp;default</sub></td>
    <td align="center"><img src=".github/assets/dsw-logo.svg" width="80" height="80" alt="DSW logo"><br><b>DSW</b><br>Windmill<br><sub>runs&nbsp;apps&nbsp;built&nbsp;for&nbsp;Microsoft&nbsp;Windows</sub></td>
    <td align="center"><img src=".github/assets/dsg-logo.svg" width="80" height="80" alt="DSG logo"><br><b>DSG</b><br>Galápagos<br><sub>runs&nbsp;apps&nbsp;built&nbsp;for&nbsp;macOS&nbsp;and&nbsp;iOS</sub></td>
  </tr>
  <tr>
    <td align="center"><sub>hosts:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>hosts:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android</sub></td>
    <td align="center"><sub>hosts:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
  </tr>
</table>

Today's builds are for Windows, macOS and Linux. Android and WASM (a web browser) are planned
hosts, and no build for them exists yet.

- **Windmill**: a windmill's sails are shaped like window frames, and they turn: Windows
  apps running on another system.
- **Galápagos**: macOS's kernel side is called Darwin, after Charles Darwin, and the
  Galápagos are the islands where he watched evolution. Like islands apart, each app runs in
  its own compartment.

Android apps run in the sibling project,
[Desktop Subsystem for Android (DSA)](https://github.com/thisisthepy/desktop-subsystem-for-android).
When the guest and the host are the same system, the product is a sandbox, and its apps
carry ` (Sandbox)` after their names.

## Architecture

<p align="center">
  <img src=".github/assets/dsx-architecture.svg" alt="DSX architecture: guest processes in isolation compartments, the real kernel as one host process, devices used through the host's own APIs behind the HAL" width="860">
</p>

## What makes it different

- **The real kernel runs as one host process.** For Linux, only the kernel's `arch/` is
  new; everything above it is the real kernel. DSG runs the real XNU. How DSW runs Windows is
  still being decided.
- **Each guest process is a host process with an isolation compartment.** The CPU's
  virtualization feature catches every system call of unchanged app code and hands it to
  the kernel process. The compartment holds no kernel, so there is no VM to boot.
- **Memory is the host's.** No fixed VM memory, no boot reservation and no second file
  cache: app memory is ordinary host process memory, the host compresses and trims it,
  and the task manager shows each guest process.
- **Devices work as they do for any host program.** The kernel process calls the host's
  own APIs behind the HAL, so there is nothing to pass through and no virtual hardware.
  A device opens on the host when a guest app opens it and is released when the app
  closes it, and host apps share it as they share it with each other. Graphics go to the
  host's Vulkan, files are read without 9p or SMB, and the network uses host sockets.
- **Guest windows keep their own look and gain the host's window features**, such as snap
  layouts, the window menu and taskbar previews. The guest desktop can also appear as a
  second screen.

## Version support

### DSL

DSL ships its own kernel and runs a distribution's user space on it. The default
distribution, Ubuntu, is supported from 24.04 LTS on, and Debian and Fedora can be added. A
version leaves the list when its publisher ends its standard support. A distribution that comes as
a `.wsl` file is installed with `dsl install --from-file <file>`.

Each installed distribution runs on a kernel process of its own. Desktops are added to a
distribution and share its kernel: `dsl desktop <distribution>` lists them. GNOME and KDE
Plasma are packages of the distribution, so your programs stay available. Zorin OS Core and Wild OS (a
beta) are for x86_64 and have a file system of their own, so programs are installed there again.

<p align="center">
  <img src=".github/assets/dsl-support.svg" alt="DSL supports Ubuntu 24.04 LTS and 26.04 LTS, Debian 13 and Fedora Linux 45" width="860">
</p>

### DSW

DSW chooses the Windows build it runs, and changes none of its files.

<p align="center">
  <img src=".github/assets/dsw-support.svg" alt="DSW supports version 26H2" width="860">
</p>

DSW does not ship Windows. You download it from Microsoft through DSW, and the Windows
licence and activation are yours.

### DSG

DSG patches XNU at one pinned release and runs the matching macOS user space.

<p align="center">
  <img src=".github/assets/dsg-support.svg" alt="DSG supports macOS 27" width="860">
</p>

## Contributing

DSX is young and still being stabilized, so every report helps, whether or not you have a
fix in hand.

<p>
  <a href="https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new"><img alt="Open an issue" src="https://img.shields.io/badge/GitHub-open%20an%20issue-24292f?logo=github&amp;logoColor=white"></a>
  <a href="https://discord.gg/MtpQnR4eQQ"><img alt="Join the Discord" src="https://img.shields.io/badge/Discord-join%20the%20chat-5865F2?logo=discord&amp;logoColor=white"></a>
</p>

- **Found a bug or have an idea?** [Open an issue](https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new). Say what you did and
  what happened, with the subsystem (DSL, DSW or DSG), your host system and its version, and
  the guest version.
- **Want to ask first or just talk it through?** Come to the
  [Discord](https://discord.gg/MtpQnR4eQQ). Questions, what you are trying to run, and early feedback are all
  welcome there.
- **Sending a change?** Work happens on the `develop` branch; releases are prepared on
  `preview`, and `main` shows the published code.
  Open bug fixes against `preview` and new features against `develop`, with one logical change per commit and a test for
  every behaviour change. Generated protocol code is never edited by hand. Please do not use
  em dashes in text: a repository check rejects them.
- **How we work.** We use three practices together:
  - **SDD (Spec Driven Development)**: the requirement is written down and agreed before the code.
  - **TDD (Test Driven Development)**: a failing test comes first, and the change makes it pass.
  - **NDD (No-Drift Development)**: a feature branch is merged into `develop` right away, and what is still missing is fixed on a new branch. Only a branch that would break other work stays open, and it keeps merging `develop` into itself.

## License

[Apache-2.0](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE).
Each third-party component keeps its own licence.

On a Windows host, a guest's files at `\\dsx` are shown through WinFsp:
[WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos](https://github.com/winfsp/winfsp).

## Trademarks

Linux is the registered trademark of Linus Torvalds in the U.S. and other countries.
Microsoft and Windows are trademarks of the Microsoft group of companies. Apple, macOS
and iOS are trademarks of Apple Inc., registered in the U.S. and other countries. iOS is a
trademark or registered trademark of Cisco in the U.S. and other countries and is used
under license. Ubuntu is a registered trademark of Canonical Ltd. Android is a trademark
of Google LLC. DSX is not affiliated with, endorsed by or sponsored by any of them.
