"""What each thread of a guest waits for, read from its kernel's memory in a Windows process.

    python -I tasks.py <process> <vmlinux>

timed.sh runs it for a kernel that did not end, before it ends it. The kernel's own records say it:
its list of tasks, and for one that sleeps the functions it is in, from the stack it left. A guest
process's thread that is in a system call is shown with the call, its arguments and where the program
made it. Tasks that wait in the same place are shown together.

It only reads, and stops nothing. vmlinux is the file the process runs: where the kernel has what is
taken from its symbols and from its own description of its types (BTF).
"""

import bisect
import ctypes
import struct
import sys

# A kernel stack, and the words at its end that hold no frame (asm/stack.h).
STACK, STACK_WORDS = 16384, 4
# PF_KTHREAD, of a task that is no program's.
KERNEL_THREAD = 0x00200000


class Image:
    """The kernel's file: its symbols, counted from the start of the image, and its types."""

    def __init__(self, path):
        with open(path, "rb") as file:
            self.bytes = file.read()
        self.arm = struct.unpack_from("<H", self.bytes, 18)[0] == 183
        at, count, names = (
            struct.unpack_from("<Q", self.bytes, 40)[0],
            *struct.unpack_from("<HH", self.bytes, 60),
        )
        heads = [struct.unpack_from("<IIQQQQIIQQ", self.bytes, at + 64 * one) for one in range(count)]
        self.sections = {self.text(heads[names][4] + head[0]): head for head in heads}
        self.symbols, code = {}, []
        table, strings = self.sections[".symtab"], self.sections[".strtab"][4]
        for name, info, _, section, value, _ in struct.iter_unpack("<IBBHQQ", self.part(".symtab")):
            if section and info & 15 in (0, 1, 2):
                named = self.text(strings + name)
                self.symbols.setdefault(named, value)
                # The code: what the file calls a function, or the assembly's names without a kind.
                if info & 15 == 2:
                    code.append((value, named))
        assert table[5], "the kernel's file has no symbols"
        self.code = sorted(code)
        self.read_types()

    def text(self, at):
        return self.bytes[at : self.bytes.index(b"\0", at)].decode()

    def part(self, name):
        head = self.sections[name]
        return self.bytes[head[4] : head[4] + head[5]]

    def named(self, place):
        """The function that `place` is in, counted from the start of the image."""
        at = bisect.bisect_right(self.code, (place, "\x7f")) - 1
        if at < 0 or place - self.code[at][0] > 0x10000:
            return "%#x" % place
        return "%s+%#x" % (self.code[at][1], place - self.code[at][0])

    def read_types(self):
        types = self.part(".BTF")
        _, _, _, length, first, size, strings, _ = struct.unpack_from("<HBBIIIII", types)
        at, end = length + first, length + first + size
        strings += length
        # How long what follows a type is: so much for each of its parts, or once.
        each = {4: 12, 5: 12, 6: 8, 13: 8, 15: 12, 19: 12}
        once = {1: 4, 3: 12, 14: 4, 17: 4}
        self.types, self.by_name = [(0, "", 0, 0, [])], {}
        while at < end:
            name, info, more = struct.unpack_from("<III", types, at)
            at += 12
            kind, parts = info >> 24 & 31, info & 0xFFFF
            name = types[strings + name : types.index(b"\0", strings + name)].decode()
            members = []
            if kind in (4, 5):
                for one in range(parts):
                    of, what, bits = struct.unpack_from("<III", types, at + 12 * one)
                    of = types[strings + of : types.index(b"\0", strings + of)].decode()
                    members.append((of, what, (bits & 0xFFFFFF if info >> 31 else bits) // 8))
                self.by_name.setdefault(name, len(self.types))
            self.types.append((kind, name, more, parts, members))
            at += each.get(kind, 0) * parts + once.get(kind, 0)

    def plain(self, what):
        """The type behind its other names and its qualifiers."""
        while self.types[what][0] in (8, 9, 10, 11, 18):
            what = self.types[what][2]
        return what

    def inside(self, what, name):
        for named, of, at in self.types[self.plain(what)][4]:
            if named == name:
                return at, of
            if not named:
                found = self.inside(of, name)
                if found:
                    return at + found[0], found[1]
        return None

    def offset(self, of, path):
        """Where `path` is in the kernel's struct `of`."""
        at, what = 0, self.by_name[of]
        for name in path.split("."):
            found = self.inside(what, name)
            assert found, "the kernel's %s has no %s" % (of, path)
            at, what = at + found[0], found[1]
        return at

    def size(self, of):
        return self.types[self.by_name[of]][2]


class Region(ctypes.Structure):
    _fields_ = [
        ("base", ctypes.c_uint64),
        ("allocation", ctypes.c_uint64),
        ("given", ctypes.c_uint32),
        ("partition", ctypes.c_uint32),
        ("size", ctypes.c_uint64),
        ("state", ctypes.c_uint32),
        ("access", ctypes.c_uint32),
        ("kind", ctypes.c_uint32),
        ("rest", ctypes.c_uint32),
    ]


class Process:
    """The memory of a process of Windows."""

    def __init__(self, number):
        self.host = ctypes.WinDLL("kernel32", use_last_error=True)
        self.host.OpenProcess.restype = ctypes.c_void_p
        # To ask about its memory and to read it.
        self.handle = self.host.OpenProcess(0x0410, False, number)
        if not self.handle:
            raise ctypes.WinError(ctypes.get_last_error())

    def read(self, at, length):
        room, got = ctypes.create_string_buffer(length), ctypes.c_size_t()
        self.host.ReadProcessMemory(
            ctypes.c_void_p(self.handle),
            ctypes.c_void_p(at),
            room,
            ctypes.c_size_t(length),
            ctypes.byref(got),
        )
        return room.raw[: got.value]

    def regions(self):
        at, region = 0, Region()
        while self.host.VirtualQueryEx(
            ctypes.c_void_p(self.handle),
            ctypes.c_void_p(at),
            ctypes.byref(region),
            ctypes.c_size_t(ctypes.sizeof(region)),
        ):
            # Memory that is there, and that neither its access nor a guard keeps from being read.
            if region.state == 0x1000 and region.access & 0xEE and not region.access & 0x100:
                yield region.base, region.size
            at = region.base + region.size


class Kernel:
    def __init__(self, memory, image):
        self.memory, self.image = memory, image
        self.comm = image.offset("task_struct", "comm")
        self.base = self.find()

    def find(self):
        """Where the image starts: where its banner is, and its first task points into it."""
        head = self.image.sections[".rodata"]
        at, first = self.image.symbols["linux_banner"], self.image.symbols["init_task"]
        place = head[4] + at - head[3]
        banner = self.image.bytes[place : self.image.bytes.index(b"\0", place)]
        step = 1 << 22
        for start, size in self.memory.regions():
            for part in range(start, start + size, step):
                # Longer than a step, so that none is missed between two.
                room = self.memory.read(part, min(step + len(banner), start + size - part))
                found = room.find(banner)
                while found >= 0:
                    base = part + found - at
                    # The process may have the file itself too, whose addresses count from 0.
                    signal = base + first + self.image.offset("task_struct", "signal")
                    here = base + self.image.symbols["init_signals"]
                    if self.memory.read(signal, 8) == struct.pack("<Q", here):
                        return base
                    found = room.find(banner, found + 1)
        raise LookupError("this kernel is not in the process")

    def number(self, at, length=8):
        got = self.memory.read(at, length)
        if len(got) != length:
            raise LookupError("nothing can be read at %#x" % at)
        return int.from_bytes(got, "little")

    def of(self, task, path, length=8):
        return self.number(task + self.image.offset("task_struct", path), length)

    def listed(self, head, path, of):
        """Each `of` in the list that begins at `head`, by its member `path`."""
        back, at, seen = self.image.offset(of, path), self.number(head), set()
        while at != head and at not in seen:
            seen.add(at)
            yield at - back
            at = self.number(at)

    def tasks(self):
        first = self.base + self.image.symbols["init_task"]
        leaders = self.image.offset("task_struct", "tasks")
        threads = self.image.offset("signal_struct", "thread_head")
        yield first
        for leader in self.listed(first + leaders, "tasks", "task_struct"):
            yield from self.listed(self.of(leader, "signal") + threads, "thread_node", "task_struct")

    def calls(self, task):
        """The functions a task that is on no processor is in, as arch_stack_walk() has them."""
        frame = "hosted_switch_frame"
        link, record = ("lr", "fp") if self.image.arm else ("ip", "bp")
        at = self.of(task, "thread.sp")
        low = self.of(task, "stack")
        high = low + STACK - STACK_WORDS * 8
        if not low <= at <= high - self.image.size(frame):
            return
        yield self.number(at + self.image.offset(frame, link))
        at = self.number(at + self.image.offset(frame, record))
        while low <= at <= high - 16 and at % 8 == 0:
            yield self.number(at + 8)
            up = self.number(at)
            if up <= at:
                return
            at = up

    def state(self, task):
        if self.of(task, "on_cpu", 4):
            return "on a processor"
        state = self.of(task, "__state", 4)
        names = {0: "ready to run", 1: "sleeps", 2: "sleeps, no signal wakes it", 0x402: "idle"}
        return names.get(state, "state %#x" % state)

    def asks(self, task):
        """What a guest thread asked the kernel, and where its program did."""
        if not self.of(task, "thread.in_syscall", 1):
            return "in no system call"
        if self.image.arm:
            # The first argument's register has the answer later.
            given = ["orig_x0"] + ["regs[%d]" % one for one in range(1, 6)]
            call, where = "syscallno", "pc"
        else:
            given, call, where = ("di", "si", "dx", "r10", "r8", "r9"), "orig_ax", "ip"
        said = ", ".join("%#x" % self.register(task, name) for name in given)
        # Where it goes on after the call.
        back = self.register(task, where)
        return "asked for call %d (%s), back at %#x" % (self.register(task, call), said, back)

    def register(self, task, name):
        name, _, which = name.partition("[")
        at = self.image.offset("task_struct", "thread.regs") + self.image.offset("pt_regs", name)
        return self.number(task + at + 8 * int(which.rstrip("]") or 0))


def main():
    image = Image(sys.argv[2])
    kernel = Kernel(Process(int(sys.argv[1])), image)
    print("the kernel is at %#x" % kernel.base)
    show(kernel, image)


def show(kernel, image):
    places = {}
    try:
        for task in kernel.tasks():
            name = kernel.memory.read(task + kernel.comm, 16).split(b"\0")[0].decode(errors="replace")
            who = "%d/%d %s" % (kernel.of(task, "tgid", 4), kernel.of(task, "pid", 4), name)
            state, asks = kernel.state(task), None
            if not kernel.of(task, "flags", 4) & KERNEL_THREAD:
                asks = kernel.asks(task)
            # Where it was last switched away from says nothing of a task that runs.
            calls = [] if state == "on a processor" else list(kernel.calls(task))
            named = tuple(image.named(call - kernel.base) for call in calls)
            places.setdefault((asks is None, state, asks, named), []).append(who)
    except LookupError as why:
        # The kernel goes on meanwhile, so a list may change under the reader.
        print("the list of tasks ends here: %s" % why)
    # The guest's programs first.
    for (_, state, asks, named), whose in sorted(places.items(), key=lambda it: it[0][0]):
        print("%s: %s%s" % (", ".join(whose), state, ", " + asks if asks else ""))
        for call in named:
            print("    " + call)


if __name__ == "__main__":
    main()
