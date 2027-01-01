# The Linux kernel as a host process

This folder holds what the project writes so that the real Linux kernel runs as one host
process: a new architecture, `arch/hosted/`, and the scripts that fetch the kernel's source
and build it. Everything above the architecture (the VFS, the network stack, the scheduler,
memory management, SELinux) is the kernel's own code, unchanged.

The kernel's source is not kept here. `build.sh` fetches the revision that `revision` names
into `.scratch/kernel-core/` and copies `arch/hosted/` into it.

Before a newer revision is taken, `tests/defences.sh source` says whether the kernel chooses other guards
for its branches than before on some processor. `build.sh` asks it too and stops then: read what changed,
follow it here and in `dsx/syscall/`, and write `tests/defences.sums` anew. After the build it looks in the
machine code whether the guards are there (`tests/defences.sh built`).

## Status

The kernel starts: `build.sh vmlinux` makes an ELF of the real kernel with this architecture,
from `tinyconfig` and `configs/hosted.config`, and a host process (`dsx/kernel/`, the `enter`
example) places it in its own memory and runs it. On one processor it goes through the whole
of `start_kernel`, starts its kernel threads, switches between them, keeps time by the host's
clock and timer, and panics with "Unable to mount root fs" when it is given no first program. The
"Core kernel test" requires exactly that.

It runs a guest process: with the test's `/init` built into the image
(`DSX_KERNEL_TEST_INIT=1`), it loads the program, opens an address space in the host for it,
tells the host which pages its tables hold (`space_map`, `space_unmap` in `asm/host.h`), reads
and writes the process's memory through those tables, has the host run the process's thread
(`guest_run`) and takes the system calls, the touches of memory and the exceptions the thread
leaves for. The kernel's physical memory is a pool of `dsx-memory`, so the same pages are
attached to the guest process. On Windows, `dsx-process` answers those calls with a host
process and a compartment for each guest process, and the test's program runs to its end
there. A host without compartments (Linux, macOS today) starts the kernel and runs no
process. A signal's handler is entered with x86-64's frame, the thread's extended state in
it (the host writes it into the kernel's pages: `guest_extended`), and `rt_sigreturn` puts
back what the frame holds. `/dev/console` is a terminal whose output the host process shows
beside the kernel's own messages (`kernel/console.c`); nothing can be read from it yet. The kernel's own mappings (`vmalloc`) are told to the host, which shows the same pages of the
kernel's memory at the same addresses of the host process (`mm/vmap.c`, `kernel_map`). BPF's
programs, seccomp's filters among them, are made into x86-64 code (`net/bpf_jit.c`) in pages that are shown there
to be run and not written; a test kernel (`tests/own-tests.config`) runs the kernel's own tests of them, of these mappings, of the guard of su (`security/su_guard_test.c`) and of who gets the guest's graphics memory (`net/graphics_memory_test.c`), as it starts. Memory the kernel frees goes
back to the host until the kernel uses it again (`mm/report.c`, `memory_free`); `/proc/hosted_free` says how much of it has not. A page that one process alone uses is in that process's own memory, and the
kernel has its bytes brought before it touches them (`mm/own.c`, `page_bring`). The parts still missing (telling every processor of a change to
the kernel's own page tables at once: `flush_tlb_all`) stop the kernel and name themselves
through the host's `print` (`hosted_not_yet`) instead of returning as if they had worked. The
kernel takes an interrupt only where it turns interrupts on, not in the middle of running code.

The kernel is position independent and begins at address 0. The host process chooses where
it goes and applies the relocations in `.rela.dyn`, then calls `hosted_start` with a table of
what it gives the kernel (`include/asm/host_table.h`, which `include/asm/host.h` includes). That
table is generated, with the host's side of it, from `dsx/kernel/host_table.calls`: a new call
goes at the end of that file, never between others, because the kernel finds each entry by its
place.

What a guest's programs see of the kernel (the system call numbers, the layout of `struct stat`,
the signal frames and the rest of the user API) has to be x86-64's exactly, because those
programs are built for x86-64 Linux. The system call table and the headers under `include/uapi/asm/` are x86-64's
already. The other user API headers still come from the kernel's generic set, and several of
those differ from x86-64's; each is to be replaced before any program runs.

A program reads the time without a system call, through the vDSO every Linux puts into it (`vdso/`).
It is the kernel's own generic one (`lib/vdso`), linked by itself, under the names the processor's
Linux gives its functions. It reads one page that the kernel's timekeeping writes and every process
maps to read only, and one of three things beside it:

- the processor's counter, where the host vouches for it (`counter_frequency` in
  `asm/host_table.h`). On Windows on x86-64 a compartment's counter is behind the host's by as
  much as the processor says beside it (`TSC_AUX`), to within `counter_slack`, so the vDSO adds the
  one and waits for the other before it gives the time, and nobody who reads after it sees an
  earlier one. The kernel leaves the counter while the computer sleeps.
- the host's own function, where the host's kernel runs the guest's code itself (`host_clock`,
  Linux): the guest process moves the host's vDSO to the end of the host's pages (`mm/host.c`).
  A host whose kernel seals its vDSO in place (`CONFIG_MSEAL_SYSTEM_MAPPINGS`) runs no guest process.
- nothing, where neither holds (Windows on ARM64): the vDSO then makes the system call, save for
  the clocks that need no counter.

A time namespace has a page of its own before that one, as on any Linux. Its futexes are everyone's:
where the host's kernel holds the queues, a wait until a time of the namespace comes to this kernel
only to have that time made the host's (`kernel/pass_here.c`). On ARM64 a signal's
handler that names no way back returns through the vDSO.

It shows folders of the host as file systems (`fs/folder.c`): `mount -t hosted <name> <where>`
mounts the folder the host process calls `<name>`. Each look at a file, each read and each
list of names is a call to the host, which answers with its own file calls, so the host's cache
of a file is the only one. Writes are the host's the same way, unless the folder is mounted
with `ro`. A folder mounted in a second place is the same file system there, as a disk is, unless
that mount gives the files to another owner. Whose the files are is what the mount says (`uid=`, `gid=`), and of a file's mode the
host keeps only whether it may be written. A file that a program
maps is the host's own cache of it too (`fs/pages.c`): the host shows 64 KiB of the file at a
time behind the kernel's memory, and each process that maps it attaches the same pages. The host
shortens no file that is shown, so the kernel takes the pages from every process before it cuts
or syncs the file, and gives the file back when its last mapping goes. No file in such a folder
may be run as a program: the host has no permission for that to tell the guest of.

With `links=<folder>` the links of the host are links in the guest too, and the guest makes links and gives a file
further names (`folder_symlink`, `folder_link`). The kernel follows them itself, by what the guest has at their text, so
none leads to anything of the host's that the guest is not shown. `<folder>` is where the guest has the host's drives.
On Windows links are read and written as WSL has them on the same volume (`dsx/files/folder_links.mingw.rs`), and so
are names with letters that Windows refuses, such as `a:b`. A mode that WSL wrote beside a file (its option `metadata`)
is the file's as long as the guest has no record of it; whose the file is stays the mount's. Without the option, as for Android's shared storage, there
are no links: a name is the file that the link leads to, when that is in the folder.

On Windows its own rules hold too: a name is found by any spelling in large and small letters, a
folder cannot be renamed while something in it is open, and a file that a program opened without
sharing it cannot be opened (`EBUSY`).

A file in such a folder can also be a disk (`fs/disk.c`): `hosted_disk=<name>=<folder>/<path>` on
the kernel's command line makes it the block device `<name>`, to be read only. A file system on it
reads its own records through the kernel's cache. With the mount option `dax` its files are the
host's own pages of the disk's file, as those of a shared folder are, and programs may be run from
them. For that an EROFS image is not compressed, its blocks are 4096 bytes, and the end of each file
is in a block of its own (`mkfs.erofs -b4096 -Enoinline_data`, as `tests/disk.sh` makes one).
What such a file holds may come to the host only as it is read: where the host says so of a file
(`file_comes`), whoever needs a piece of 64 KiB that is not there sleeps until the host has it, or says that
it does not come (`fs/pieces.c`). Nobody waits with a lock that others need. A piece goes again when the host asks
for that (`file_goes`): it is taken from every program first, and stays when one uses it meanwhile. A write that finds
the host's volume full waits until such pieces made room (`room_want`), and fails only when none could go.

A page of a file that is used this way is not the kernel's, but its record is, and so is the inode that has it.
Nobody says when the last use of one is over. So when the host says that nobody looks at the guest any more, what is
shown goes of which no program has a page, with the records of the pages (`hosted_pieces_rest()`, `fs/places.c`), and
the inodes can go with the others that nothing uses. What is asked for next is shown again, 64 KiB at a time.

`hosted_disk_writable=` names a disk the guest may write in the same way. It has no `dax`, and what
was written is on the host's disk once the guest flushed it. What the guest discards takes no room
there any more, also when it is a few blocks at a time and the host gives room back only in larger
pieces: on a disk that `hosted_disk_grows=` names, a piece goes back once all of it is zeros.
Its file is read and written past the host's cache, in whole pages, so only the
kernel's cache holds it in memory. When the host gives a key for the disk
(`dsx-process-kernel --disk-key <name>`, the key's 32 bytes first on the process's input), every
page of it is encrypted on the host's disk with AES-256-XTS, and nothing a file system keeps there,
names and sizes included, is plain text. `tests/encrypt-disk.py` encrypts a disk the same way.
With `hosted_disk_later` on the command line, disks also come and go while the kernel runs: a program
with `CAP_SYS_ADMIN` outside every PID namespace writes `read`, `write` or `grow` and
`<name>=<folder>/<path>` to `/sys/devices/platform/hosted/add`, and a disk's name to `remove` beside
it. A disk that something still uses is not removed (`EBUSY`). Once one is, the host has its file
closed and may move or delete it.

The guest's data is the file system `hosted_data` (`fs/data.c`), laid over a folder of an ext4:
`mount -t hosted_data -o contents=<folder>/<path> <the ext4's folder> /data`. Names, owners,
modes, labels, extended attributes, ACLs, quotas and the keys and rules of encryption stay in the
ext4, which gets every call about them. What a regular file holds is in a file of the host's folder
under `<path>`, named after the file's inode (`<number / 4096>/<number>`, in hexadecimal), and
encrypted as ext4 would keep it on its own disk, with the file's key. Those files are read and
written past the host's cache, but for what a rename still has to give the host: that goes through
it, so that the program waits for no disk. What `read()` returns is decrypted in a page that the call takes for
its own time; a page a program maps is in that program's memory, and the kernel keeps neither. A
page of which only a part was written waits in the kernel's memory for the rest, until the file is
synced or the kernel writes out what is old, so a program that writes a line at a time has each
page encrypted and written once. At most 16 pages of a file and 16 MiB in all wait so. A
fault reads ahead as the kernel does for a mapped file, into the faulting program's memory as well.
`/proc/self/mountstats` says how many times the host's files were read, how many of them ext4's
journal had on the host's disk before its own (`fs/order.c`), and how many pages wait. The
bytes written reach the host's disk before ext4's length points at them, and the host's file of a
removed file is emptied, for the next file of its number, once ext4's disk has the removal. After a
crash between the two, the ext4's own list of what is not done names the files, and their host files
are emptied, or cut, as the ext4 is mounted (`fs/left.c`). Nobody asks ext4's journal for that: it
writes a transaction out some seconds after the first change, and says so (`fs/order.c`). A write that
finds no room has it do so at once, for all that waits. Until then `statfs()` counts the room as free, as
ext4 does with its own: Android removes caches until enough is free, and would remove too many.
How large `/data` is and how much is free are the host's disk's. The ext4 is mounted without
`inlinecrypt`, and a guest's policy names the file system `hosted_data` with `fs_use_xattr`.

A program of the guest reaches one of the host through the device `/dev/host-<name>`
(`net/link.c`), which is there for each name the host process was given
(`dsx-process-kernel --link <name>=<place>`, a named pipe's whole name on Windows). The host's own
word on whose the pipe is decides whether the guest gets the connection: with `--link` it is this
process's user's, and with `--service-link` the host's service's. The device's
owner and mode, and its label, say who may. The program opens it and asks for a connection with the
`ioctl` in `asm/hosted_link.h`, and has the file of a connected stream socket. Its bytes are copied
once between the program and the host process, and no packet is made of them.

A port that a program of the guest has at every address is the host's port too, so the guest is
refused one that a program of the host has there, as Linux refuses it. One case differs on Windows and
macOS. When the guest shares a UDP port at every address (`SO_REUSEADDR`, `SO_REUSEPORT`) and a program
of the host has that port at one address of a network without sharing it, Linux refuses the guest and
these hosts give it the port. What is sent to that one address reaches the host's program, and the guest
hears the rest. It is left so because programs that look for others on the network (mDNS) share a port
in this way, and a refusal would keep them from finding any.

With `CONFIG_HOSTED_FENCE` the guest has the device `/dev/dsa_sync` (`kernel/fence.c`), for the
driver of a GPU whose work a program of the host does. The driver gives out a fence as a sync file
as soon as the work is sent, and signals it with the `ioctl`s in `asm/hosted_fence.h` when the host
says the work is done. A fence whose program is killed is signalled with an error, so nobody waits
for it.

The guest's first files can come from the host too (`first_files` in `asm/host.h`): an archive at the
end of the kernel's memory, which the kernel unpacks beside the files it carries inside itself, as
it does with a boot loader's. `dsx-process-kernel --first-files` gives one.

A kernel can have SELinux and AppArmor at work at once (`CONFIG_HOSTED_SELINUX_AND_APPARMOR`,
`security/labels.c`), of which Linux starts only one. It is off unless a guest's options ask for it. `tests/labels/`
starts such a kernel with a small policy for each. Look at that file again with every new revision of
the kernel: it clears a mark in a table that Linux means for itself, and stands in for four of its functions.

## Building

On Linux, with clang, lld, flex, bison and bc:

```sh
dsx/kernel/linux/build.sh config    # the configuration
dsx/kernel/linux/build.sh prepare   # the headers every file is compiled against
dsx/kernel/linux/build.sh vmlinux   # the kernel as an ELF file
```

`DSX_KERNEL_ARCH` names the processor, `x86_64` (the default) or `arm64`: the kernel runs on the
host's own processor, so a host of each needs its kernel. `DSX_KERNEL_SRC` names an existing
checkout to use instead of fetching, and `DSX_KERNEL_OUT` the output folder.

### A compile check on Windows

On a Windows machine with WSL 2, the files a change touched compile in seconds, without
waiting for the "Core kernel test":

```powershell
pwsh scripts/kernel-toolchain.ps1                  # once: makes the build environment
pwsh scripts/compile-check.ps1 kernel-c            # the files this worktree changed
pwsh scripts/compile-check.ps1 kernel-c <worktree> -All   # every file of arch/hosted
pwsh scripts/compile-check.ps1 kernel-c -Arch arm64        # for one processor only
```

`kernel-toolchain.ps1` makes a WSL distribution of its own, `dsx-kernel-build`, from Canonical's
Ubuntu 24.04 image (checked against Canonical's SHA256SUMS), with the packages the workflow
installs and the ARM64 cross compiler (`gcc-aarch64-linux-gnu`, `binutils-aarch64-linux-gnu`). It checks out the pinned revision from `.scratch/kernel-core/src.git` when that clone
is there, and runs `build.sh config` and `build.sh prepare` once for each processor. All of it, the distribution's
disk included, is in `.scratch/kernel-toolchain/`; the user's own WSL distributions and
`.wslconfig` are not touched. Run again, it does only what is missing, and configures the kernel
again when the revision or the architecture's configuration changed. `-Remove` unregisters the
distribution and deletes the folder.

`compile-check.ps1 kernel-c` takes the files the worktree changed against `upstream/develop`,
copies its `dsx/kernel/linux/` into the build environment, and compiles those objects with
`make <file>.o` on four cores at the lowest priority, for x86_64 and for arm64. A file whose
name ends in `_x86_64` or `_arm64` is one processor's and compiles for that one alone. A changed header compiles all of
`arch/hosted/` and the kernel's files that use its headers most. A changed configuration
configures the kernel again first. The exit code is the compiler's, and the errors are listed
again at the end. The distribution stops when the check ends, so WSL gives its memory back. It
does not link the kernel: whether `vmlinux` links is still the workflow's to say.

## Licence

The files here that become part of the kernel are "GPL-2.0-only OR Apache-2.0", each with its
SPDX line: the kernel takes them under the GPL, and the rest of the project under Apache-2.0.
They are written for this project and are not copied from another architecture of the
kernel, whose files are GPL only.
