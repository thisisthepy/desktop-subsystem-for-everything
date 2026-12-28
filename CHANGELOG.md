# Changelog

## v0.0.1 (2026-12-28)

The first release of DSX, an early pre-release to look at and not to depend on. It was published as
it stood, without waiting for all of its tests. One subsystem runs apps: DSL, Desktop Subsystem for
Linux. Keep a copy of what matters to you: `dsl export` makes one of a distribution.

### What runs where

| Subsystem | In this release |
| --- | --- |
| DSL | Windows on x64, and Linux on x86_64 and ARM64. There are installers for macOS on Apple silicon and for Windows on ARM64 too, but nobody has seen a distribution start there yet. |
| DSW | An installer for Windows on x64, version 26H2, to look at: no app runs yet. The real NT kernel starts, without a copy of Windows' files, as far as the sign-in screen of the guest, which nothing shows yet. |
| DSG | An installer for Windows on x64, and a .deb and an .rpm for Linux on x86_64, to look at: no app runs yet. The real XNU starts as a program of the host and runs a first small program. |

### DSL
- Ubuntu Server 26.04 LTS or 24.04 LTS on a real Linux kernel that runs as a program of your
  computer, without a virtual machine. Zorin OS Core can be added on x86_64. Each is downloaded from
  its publisher when you install it.
- `dsl install`, `dsl shell`, `dsl start`, `dsl stop` and `dsl status`, for several distributions
  side by side, each with its own default user, settings and size limit.
- `apt` and the network work, the services you turn on start again with the distribution, and Docker
  runs from the distribution's own packages.
- A server in a distribution answers at the host's `localhost`, and `dsl port` turns a port off or
  gives it another number.
- What you write in a distribution is in files of the host, so there is no virtual disk that only
  grows. `dsl export`, `dsl import` and `dsl move` copy a distribution and take it elsewhere, and
  `dsl import` also reads what WSL exported.
- On Windows, a program of Windows starts from the distribution's shell.
- Apps with a window open in windows of the host. They draw without the GPU on Windows.
- One settings app, on each host.
- A distribution follows the host's time zone, also when it changes. `[time]` in `/etc/wsl.conf` or
  the settings turn that off.

### DSW
- `dsw-kernel` starts the guest from the files of the Windows that is installed, which it reads and
  does not change. The terminal says how far it is: Enter has it say how the guest stands, and
  Ctrl+C ends it.
- The kernel's public symbols are needed for that. The first start gets them from Microsoft's server
  for that kernel, and keeps them with the guest's disk in `%LOCALAPPDATA%\DSW`.
- The installer has no file of Microsoft's, no symbols and no licence of Windows, and it changes no
  setting of Windows but the path. The guest's disk driver in it is our own, and only the guest loads it.
- A removal leaves `%LOCALAPPDATA%\DSW`, the guest's own disk. Delete the folder if you do not want it.
- `dsw system` says which system the guest is started from.

### DSG
- `dsg-kernel` starts XNU with 1 GiB of memory at most, prints what the kernel says, and runs a first
  program that says one line. Then the kernel stops with a panic, as it has nothing more to run.
- The kernel is built from Apple's published source with our changes, which the release has as a file
  of its own, and without Apple's corecrypto.

### Not finished
- DSW and DSG run no app, have no window and are not in the settings app. Both need Windows Hypervisor
  Platform on Windows, and say so when it is off: their installers do not turn it on.
- DSG's kernel is built without the protection that keeps its types apart, and says so as it starts.
- DSG's user space (dyld, libSystem and more) is built from source and is not in its installer, since
  the kernel starts no program that uses it yet.
- A test of this version's start without a connection failed on Linux ARM64 in one of its runs. That
  belongs to distributions that come in pieces instead of as a whole, which this release has turned
  off.
- The installers and programs are not signed, so the system warns that it does not know their
  publisher.
- DSL does not update itself: `dsl update` says so. DSW and DSG have no such command. Install a later version from its release. Your
  distributions stay.
- App windows, sound, shared folders, `\\dsx` and CUDA are in this release and have not been checked
  on enough real computers. CUDA has not been checked with an NVIDIA GPU.
- `docker run` takes longer than with Docker on the host itself.
