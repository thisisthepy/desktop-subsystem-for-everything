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

DSX is in design. Nothing is released yet.

## Guests

<table>
  <tr>
    <td align="center" width="33%"><img src=".github/assets/dsl-logo.svg" width="80" height="80" alt="DSL logo"><br><b>DSL</b><br>Desktop Subsystem for Linux<br><sub>Linux distributions, Ubuntu Server by default</sub></td>
    <td align="center" width="33%"><img src=".github/assets/dsw-logo.svg" width="80" height="80" alt="DSW logo"><br><b>DSW</b><br><sub>runs apps built for Microsoft Windows</sub></td>
    <td align="center" width="33%"><img src=".github/assets/dsg-logo.svg" width="80" height="80" alt="DSG logo"><br><b>DSG</b><br><sub>runs apps built for macOS and iOS</sub></td>
  </tr>
  <tr>
    <td align="center"><sub>hosts: Windows, macOS, Linux, Android</sub></td>
    <td align="center"><sub>hosts: Windows, macOS, Linux</sub></td>
    <td align="center"><sub>hosts: Windows, macOS, Linux</sub></td>
  </tr>
</table>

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
  new; everything above it is the real kernel. DSW patches the real Windows NT kernel's
  hardware layer at install time. DSG runs the real XNU.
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

## DSW version support

DSW chooses the Windows build it runs and fits its kernel patches to that build.

<p align="center">
  <img src=".github/assets/dsw-support.svg" alt="DSW supports version 26H2" width="860">
</p>

DSW does not ship Windows. You download it from Microsoft through DSW, and the Windows
licence and activation are yours.

## License

[Apache-2.0](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE).
Each third-party component keeps its own licence.

## Trademarks

Linux is the registered trademark of Linus Torvalds in the U.S. and other countries.
Microsoft and Windows are trademarks of the Microsoft group of companies. Apple, macOS
and iOS are trademarks of Apple Inc., registered in the U.S. and other countries. iOS is a
trademark or registered trademark of Cisco in the U.S. and other countries and is used
under license. Ubuntu is a registered trademark of Canonical Ltd. Android is a trademark
of Google LLC. DSX is not affiliated with, endorsed by or sponsored by any of them.
