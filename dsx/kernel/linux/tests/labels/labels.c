// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * SELinux and AppArmor are at work in one kernel at once: each refuses what its own policy refuses,
 * and what the other one's policy allows goes on (arch/hosted/security/labels.c).
 *
 * It is the first program of a kernel of its own (rdinit=/init), whose first files are this program,
 * /policy (policy.conf beside this file, compiled) and /profile (the file `profile`, compiled).
 * .github/scripts/kernel/labels.sh makes them and runs it. There are three programs:
 *
 *  - The first program stands for a distribution. It has started before there is an SELinux policy, as
 *    a distribution has that Android is added to later, and loads the policy itself.
 *  - A child of it has an AppArmor profile of its own, as a service of the distribution has.
 *  - /android/init, which is this program too, stands for Android: SELinux gives it a domain of its
 *    own as it starts.
 *
 * With the word "cost" it says instead what calls of the kernel take and how much memory the kernel
 * uses for files. With "cost policy" the SELinux policy is loaded and enforced for that.
 *
 * It uses no library (cost.c says how it is built). It ends with status 1 when something is not as it
 * should be, at which the kernel panics.
 */

typedef unsigned long word;
typedef unsigned int half;
typedef unsigned short quarter;

#define AT_CWD (-100)
#define READ_ONLY 0
#define READ_WRITE 2
#define MADE 0100
#define EACCES 13
#define SIGCHLD 17

#if defined(__x86_64__)

enum { READ = 0, WRITE = 1, CLOSE = 3, SOCKET = 41, BIND = 49, SOCKETPAIR = 53, GETSOCKOPT = 55, CLONE = 56,
       EXECVE = 59, WAIT4 = 61, KILL = 62, GETPPID = 110, MOUNT = 165, REBOOT = 169, SETXATTR = 188,
       CLOCK = 228, EXIT_ALL = 231, OPENAT = 257, MKDIRAT = 258, FSTATAT = 262, PIPE2 = 293,
       LSM_GET_SELF_ATTR = 459 };

static long call(long number, long a, long b, long c, long d, long e)
{
	register long r10 __asm__("r10") = d;
	register long r8 __asm__("r8") = e;
	long result;

	__asm__ volatile("syscall" : "=a" (result)
			 : "a" (number), "D" (a), "S" (b), "d" (c), "r" (r10), "r" (r8)
			 : "rcx", "r11", "memory");
	return result;
}

__asm__(
"	.text\n"
"	.globl _start\n"
"_start:	xorl %ebp, %ebp\n"
"	movq %rsp, %rdi\n"
"	andq $-16, %rsp\n"
"	call begin\n"
"	ud2\n");

#elif defined(__aarch64__)

enum { SETXATTR = 5, MKDIRAT = 34, MOUNT = 40, OPENAT = 56, CLOSE = 57, PIPE2 = 59, READ = 63, WRITE = 64,
       FSTATAT = 79, EXIT_ALL = 94, CLOCK = 113, KILL = 129, REBOOT = 142, GETPPID = 173, SOCKET = 198,
       SOCKETPAIR = 199, BIND = 200, GETSOCKOPT = 209, CLONE = 220, EXECVE = 221, WAIT4 = 260,
       LSM_GET_SELF_ATTR = 459 };

static long call(long number, long a, long b, long c, long d, long e)
{
	register long x8 __asm__("x8") = number;
	register long x0 __asm__("x0") = a;
	register long x1 __asm__("x1") = b;
	register long x2 __asm__("x2") = c;
	register long x3 __asm__("x3") = d;
	register long x4 __asm__("x4") = e;

	__asm__ volatile("svc #0" : "+r" (x0)
			 : "r" (x8), "r" (x1), "r" (x2), "r" (x3), "r" (x4) : "memory");
	return x0;
}

__asm__(
"	.text\n"
"	.globl _start\n"
"_start:	mov x29, #0\n"
"	mov x0, sp\n"
"	bl begin\n"
"	brk #1\n");

#else
#error "this processor has no calls here"
#endif

static word length_of(const char *text)
{
	word length = 0;

	while (text[length])
		length++;
	return length;
}

/* A line goes out in one write, so that those of two programs do not mix. */
static char line[256];
static word line_length;

static void put(const char *text)
{
	while (*text && line_length < sizeof(line) - 1)
		line[line_length++] = *text++;
}

static void put_number(word number)
{
	char digits[24];
	word at = sizeof(digits) - 1;

	digits[at] = 0;
	do
		digits[--at] = (char)('0' + number % 10);
	while (number /= 10);
	put(digits + at);
}

static void say(void)
{
	line[line_length++] = '\n';
	call(WRITE, 1, (long)line, (long)line_length, 0, 0);
	line_length = 0;
}

static __attribute__((noreturn)) void leave(int status)
{
	for (;;)
		call(EXIT_ALL, status, 0, 0, 0, 0);
}

static __attribute__((noreturn)) void fail(const char *what, long result)
{
	line_length = 0;
	put("labels: failed: ");
	put(what);
	if (result < 0) {
		put(": error ");
		put_number((word)-result);
	}
	say();
	leave(1);
}

static long must(long result, const char *what)
{
	if (result < 0)
		fail(what, result);
	return result;
}

/* Refused by a security module, and not for another reason. */
static void refused(long result, const char *what)
{
	if (result != -EACCES)
		fail(what, result);
}

static int same(const char *one, const char *two)
{
	while (*one && *one == *two)
		one++, two++;
	return *one == *two;
}

static int has(const char *text, word length, const char *what)
{
	word at, most = length_of(what), next;

	for (at = 0; at + most <= length; at++) {
		for (next = 0; next < most && text[at + next] == what[next]; next++)
			;
		if (next == most)
			return 1;
	}
	return 0;
}

static long opened(const char *path)
{
	long file = call(OPENAT, AT_CWD, (long)path, READ_ONLY, 0, 0);

	if (file >= 0)
		call(CLOSE, file, 0, 0, 0, 0);
	return file;
}

/* All of a file, with a 0 after it. */
static word all_of(const char *path, char *into, word room)
{
	long file = must(call(OPENAT, AT_CWD, (long)path, READ_ONLY, 0, 0), path), now;
	word length = 0;

	while ((now = must(call(READ, file, (long)(into + length), (long)(room - 1 - length), 0, 0), path)))
		length += (word)now;
	call(CLOSE, file, 0, 0, 0, 0);
	if (length == room - 1)
		fail("a file is longer than there is room for", 0);
	into[length] = 0;
	return length;
}

/* In one write, as the kernel takes a policy. */
static void write_to(const char *path, int how, const char *bytes, word length)
{
	long file = must(call(OPENAT, AT_CWD, (long)path, how, 0755, 0), path);

	if ((word)must(call(WRITE, file, (long)bytes, (long)length, 0, 0), path) != length)
		fail("a write was cut short", 0);
	call(CLOSE, file, 0, 0, 0, 0);
}

static char bytes[1 << 20];

static void copy(const char *from, const char *to, int how)
{
	write_to(to, how, bytes, all_of(from, bytes, sizeof(bytes)));
}

static void place(const char *path, const char *type)
{
	must(call(MKDIRAT, AT_CWD, (long)path, 0755, 0, 0), path);
	must(call(MOUNT, (long)type, (long)path, (long)type, 0, 0), path);
}

static void label(const char *path, const char *name)
{
	must(call(SETXATTR, (long)path, (long)"security.selinux", (long)name, (long)length_of(name) + 1, 0),
	     "giving a file its label");
}

static void reads(const char *path, const char *what)
{
	char text[128];

	all_of(path, text, sizeof(text));
	/* A name of SELinux's may have its 0 counted in. */
	if (!same(text, what)) {
		put("labels: ");
		put(path);
		put(" says ");
		put(text);
		say();
		fail("another label than expected", 0);
	}
}

/* Netlink, for the audit's rules and for a rule of the firewall. */

#define NETLINK 16
#define RAW 3
#define FOR_AUDIT 9
#define FOR_FIREWALL 12
#define REQUEST 1
#define ACK 4
#define CREATE 0x400
#define ANSWER 2	/* NLMSG_ERROR, which says 0 when all is well */

struct message {
	half length;
	quarter type, flags;
	half number, port;
	unsigned char data[2048];
};
#define HEAD 16

static long netlink(int what)
{
	return must(call(SOCKET, NETLINK, RAW, what, 0, 0), "a netlink socket");
}

/* The next answer to what was asked. */
static void answered(long from, const char *what)
{
	static struct message heard;

	do
		must(call(READ, from, (long)&heard, sizeof(heard), 0, 0), what);
	while (heard.type != ANSWER);
	must(*(int *)heard.data, what);
}

static void tell_audit(quarter type, const void *data, word length, const char *what)
{
	static struct message message;
	const unsigned char *from = data;
	long audit = netlink(FOR_AUDIT);
	word at;

	message.length = (half)(HEAD + length);
	message.type = type;
	message.flags = REQUEST | ACK;
	for (at = 0; at < length; at++)
		message.data[at] = from[at];
	must(call(WRITE, audit, (long)&message, message.length, 0, 0), what);
	answered(audit, what);
	call(CLOSE, audit, 0, 0, 0, 0);
}

#define ADD_RULE 1011
#define DELETE_RULE 1012
#define USER_AVC 1107
#define ROLE 14
#define TYPE 15
#define EQUAL 0x40000000

/* Nothing a program with this label says is to be recorded. */
static void rule(quarter what, half field, const char *name)
{
	static struct {
		half list, action, fields, calls[64], field[64], value[64], how[64], length;
		char names[64];
	} rule;
	word at;

	rule.fields = 1;
	rule.field[0] = field;
	rule.how[0] = EQUAL;
	rule.length = rule.value[0] = (half)length_of(name);
	for (at = 0; at < rule.length; at++)
		rule.names[at] = name[at];
	/* The kernel wants the names' own length and no more. */
	tell_audit(what, &rule, (word)((char *)rule.names - (char *)&rule) + rule.length,
		   "a rule of the audit by label");
}

static void record(const char *text)
{
	tell_audit(USER_AVC, text, length_of(text) + 1, "a record for the audit");
}

/* Listens to the audit until it has `last`, before which it must have, or must not have, `other`. */
static void hears(long audit, const char *last, const char *other, int expected)
{
	int was = 0;

	for (;;) {
		long length = must(call(READ, audit, (long)bytes, sizeof(bytes), 0, 0), "the audit's records");

		was |= has(bytes, (word)length, other);
		if (has(bytes, (word)length, last))
			break;
	}
	if (was != expected) {
		put("labels: about the record \"");
		put(other);
		put("\":");
		say();
		fail(was ? "it is there, although a rule leaves it out" : "it is missing", 0);
	}
}

static unsigned char batch[1024] __attribute__((aligned(4)));
static word batch_length;

static void add(const void *data, word length)
{
	const unsigned char *from = data;

	while (length--)
		batch[batch_length++] = *from++;
	while (batch_length % 4)
		batch[batch_length++] = 0;
}

static word begin_message(quarter type, quarter flags, unsigned char family, quarter about)
{
	struct { half length; quarter type, flags; half number, port; unsigned char family, version, about[2]; }
		head = { 0, type, flags, 0, 0, family, 0, { (unsigned char)(about >> 8), (unsigned char)about } };
	word at = batch_length;

	add(&head, sizeof(head));
	return at;
}

static void end_message(word at)
{
	*(half *)(batch + at) = (half)(batch_length - at);
}

static void add_attribute(quarter type, const void *data, word length)
{
	quarter head[2] = { (quarter)(4 + length), type };

	add(head, sizeof(head));
	add(data, length);
}

/* The firewall asks the kernel for the number of a name that only SELinux knows. */
static void mark_packets(const char *name)
{
	static const unsigned char secmark[4] = { 0, 0, 0, 8 };
	long firewall = netlink(FOR_FIREWALL);
	quarter nested[2];
	word at;

	batch_length = 0;
	end_message(begin_message(0x10, REQUEST, 0, 10));
	at = begin_message(10 << 8, REQUEST | ACK | CREATE, 1, 0);
	add_attribute(1, "labels", 7);
	end_message(at);
	at = begin_message(10 << 8 | 18, REQUEST | ACK | CREATE, 1, 0);
	add_attribute(1, "labels", 7);
	add_attribute(2, "mark", 5);
	add_attribute(3, secmark, sizeof(secmark));
	nested[0] = (quarter)(8 + length_of(name) + 1);
	nested[1] = 0x8000 | 4;
	add(nested, sizeof(nested));
	add_attribute(1, name, length_of(name) + 1);
	end_message(at);
	end_message(begin_message(0x11, REQUEST, 0, 10));
	must(call(WRITE, firewall, (long)batch, (long)batch_length, 0, 0), "a rule of the firewall by label");
	answered(firewall, "a table of the firewall");
	answered(firewall, "a rule of the firewall by label");
	call(CLOSE, firewall, 0, 0, 0, 0);
}

#define DISTRIBUTION "u:r:distribution"
#define ANDROID "u:r:android"
#define SAID_OWN "said by the program with a profile"
#define SAID_ANDROID "said by Android"

static void both_labels(void)
{
	/* struct lsm_ctx: whose, flags, the record's length, the name's length, the name. */
	static word attributes[128];
	half room = sizeof(attributes);
	long count = must(call(LSM_GET_SELF_ATTR, 100, (long)attributes, (long)&room, 0, 0),
			  "the labels of every module");
	const char *second = (const char *)attributes + attributes[2];

	if (count != 2 || attributes[0] != 101 || *(const word *)second != 104 ||
	    !same((const char *)(attributes + 4), DISTRIBUTION))
		fail("the kernel does not give both labels of a program", 0);
}

/* What the program with a profile finds, once with no SELinux policy yet and then with one. */
static void confined(long orders, long answers)
{
	static const char enter[] = "changeprofile own";
	char order;

	write_to("/proc/self/attr/apparmor/current", READ_WRITE, enter, sizeof(enter) - 1);
	while (must(call(READ, orders, (long)&order, 1, 0, 0), "an order") == 1) {
		reads("/proc/self/attr/apparmor/current", "own (enforce)\n");
		must(opened("/distribution/allowed"), "AppArmor refuses a file that the profile allows");
		refused(opened("/distribution/refused"), "AppArmor does not refuse what the profile denies");
		if (order == 'p') {
			reads("/proc/self/attr/current", DISTRIBUTION);
			refused(opened("/android/own"), "SELinux does not refuse Android's file to a program with a profile");
			both_labels();
			record(SAID_OWN);
		}
		must(call(WRITE, answers, (long)&order, 1, 0, 0), "an answer");
	}
	leave(0);
}

static long orders[2], answers[2];

static void ask(char order)
{
	char answer;

	must(call(WRITE, orders[1], (long)&order, 1, 0, 0), "an order");
	if (must(call(READ, answers[0], (long)&answer, 1, 0, 0), "an answer") != 1)
		fail("the program with a profile ended", 0);
}

static void pipe_of(long ends[2])
{
	int two[2];

	must(call(PIPE2, (long)two, 0, 0, 0, 0), "a pipe");
	ends[0] = two[0];
	ends[1] = two[1];
}

static __attribute__((noreturn)) void android(void)
{
	reads("/proc/self/attr/current", ANDROID);
	reads("/proc/self/attr/apparmor/current", "unconfined\n");
	must(opened("/android/own"), "SELinux refuses Android its own file");
	refused(opened("/android/secret"), "SELinux does not refuse Android what its policy keeps from it");
	refused(opened("/distribution/allowed"), "SELinux does not refuse Android the distribution's file");
	refused(call(KILL, 1, 0, 0, 0, 0), "SELinux does not refuse Android a signal to the distribution");
	record(SAID_ANDROID);
	leave(0);
}

static void run_android(void)
{
	const char *const arguments[] = { "/android/init", "android", 0 }, *const none[] = { 0 };
	long child = must(call(CLONE, SIGCHLD, 0, 0, 0, 0), "a new process");
	int status = 1;

	if (!child) {
		must(call(EXECVE, (long)arguments[0], (long)arguments, (long)none, 0, 0), "starting Android's program");
		leave(1);
	}
	must(call(WAIT4, child, (long)&status, 0, 0, 0), "waiting for Android's program");
	if (status)
		fail("Android's program ended as it should not", 0);
}

/* AppArmor refuses and SELinux refuses, each its own, and the distribution goes on with the rest. */
static void each_refuses(void)
{
	ask('p');
	run_android();
	must(opened("/distribution/allowed"), "the distribution is refused its own file");
	must(opened("/distribution/refused"), "a program without a profile is refused a file by one");
	refused(opened("/android/own"), "SELinux does not refuse Android's file to the distribution");
}

static void sockets(void)
{
	char name[64];
	int two[2];
	half length = sizeof(name);

	must(call(SOCKETPAIR, 1, 1, 0, (long)two, 0), "a pair of sockets");
	must(call(GETSOCKOPT, two[0], 1, 31, (long)name, (long)&length), "the label of a socket's other end");
	if (!same(name, DISTRIBUTION))
		fail("the label of a socket's other end is not SELinux's", 0);
}

static void load_policy(void)
{
	copy("/policy", "/sys/fs/selinux/load", READ_WRITE);
}

static void load_profile(void)
{
	copy("/profile", "/sys/kernel/security/apparmor/.replace", 1);
}

static void enforce(void)
{
	write_to("/sys/fs/selinux/enforce", READ_WRITE, "1", 1);
}

static __attribute__((noreturn)) void power_off(void)
{
	/* LINUX_REBOOT_CMD_POWER_OFF */
	must(call(REBOOT, 0xfee1dead, 672274793, 0x4321fedc, 0, 0), "powering off");
	fail("the kernel went on", 0);
}

static void test(void)
{
	struct { quarter family, none; half port, groups; } records = { NETLINK, 0, 0, 1 };
	long child, audit;
	word length = all_of("/sys/kernel/security/lsm", bytes, sizeof(bytes));

	put("labels: the kernel's security modules: ");
	put(bytes);
	say();
	if (!has(bytes, length, "selinux") || !has(bytes, length, "apparmor"))
		fail("SELinux and AppArmor are not both at work", 0);

	/* The distribution alone, before anything of Android is there. */
	write_to("/distribution/allowed", READ_WRITE | MADE, "a", 1);
	write_to("/distribution/refused", READ_WRITE | MADE, "r", 1);
	load_profile();
	pipe_of(orders);
	pipe_of(answers);
	child = must(call(CLONE, SIGCHLD, 0, 0, 0, 0), "a new process");
	if (!child) {
		call(CLOSE, orders[1], 0, 0, 0, 0);
		call(CLOSE, answers[0], 0, 0, 0, 0);
		confined(orders[0], answers[1]);
	}
	call(CLOSE, orders[0], 0, 0, 0, 0);
	call(CLOSE, answers[1], 0, 0, 0, 0);
	ask('b');
	put("labels: AppArmor refuses with no SELinux policy loaded");
	say();

	/* Android's policy comes, to a distribution that has long started. */
	load_policy();
	enforce();
	reads("/sys/fs/selinux/enforce", "1");
	reads("/proc/self/attr/current", DISTRIBUTION);
	put("labels: a program from before the policy has the distribution's domain");
	say();
	place("/android", "tmpfs");
	write_to("/android/own", READ_WRITE | MADE, "o", 1);
	write_to("/android/secret", READ_WRITE | MADE, "s", 1);
	copy("/init", "/android/init", READ_WRITE | MADE);
	label("/android/own", "u:object_r:android_file");
	label("/android/secret", "u:object_r:android_secret");
	label("/android/init", "u:object_r:android_exec");

	audit = netlink(FOR_AUDIT);
	must(call(BIND, audit, (long)&records, sizeof(records), 0, 0), "listening to the audit");
	each_refuses();
	record("both were heard");
	hears(audit, "both were heard", SAID_ANDROID, 1);
	put("labels: SELinux and AppArmor each refuse what their own policy refuses, and nothing else");
	say();
	sockets();
	mark_packets("u:object_r:unlabeled");

	/* A rule by a type of SELinux's, and one by a profile of AppArmor's. */
	rule(ADD_RULE, TYPE, "android");
	each_refuses();
	record("Android was left out");
	hears(audit, "Android was left out", SAID_ANDROID, 0);
	rule(ADD_RULE, ROLE, "own");
	ask('p');
	record("the profile was left out");
	hears(audit, "the profile was left out", SAID_OWN, 0);
	/* Each policy is loaded once more while the other one is at work. */
	load_policy();
	load_profile();
	each_refuses();
	record("Android was left out again");
	hears(audit, "Android was left out again", SAID_ANDROID, 0);
	rule(DELETE_RULE, ROLE, "own");
	rule(DELETE_RULE, TYPE, "android");
	each_refuses();
	record("the rules are gone");
	hears(audit, "the rules are gone", SAID_OWN, 1);
	put("labels: the audit's rules by label ask the module that knows the label");
	say();

	call(CLOSE, orders[1], 0, 0, 0, 0);
	put("labels: SELinux and AppArmor are at work together");
	say();
}

static word now(void)
{
	word at[2];

	call(CLOCK, 1, (long)at, 0, 0, 0);
	return at[0] * 1000000000 + at[1];
}

#define TURNS 7
#define TIMES 100000
#define FILES 4000

static void one(int what, long file, const int two[2])
{
	static word about[32];
	char byte = 0;

	switch (what) {
	case 0:
		call(GETPPID, 0, 0, 0, 0, 0);
		break;
	case 1:
		call(READ, file, (long)&byte, 1, 0, 0);
		break;
	case 2:
		call(FSTATAT, AT_CWD, (long)"/distribution/allowed", (long)about, 0, 0);
		break;
	case 3:
		call(CLOSE, call(OPENAT, AT_CWD, (long)"/distribution/allowed", READ_ONLY, 0, 0), 0, 0, 0, 0);
		break;
	default:
		call(WRITE, two[1], (long)&byte, 1, 0, 0);
		call(READ, two[0], (long)&byte, 1, 0, 0);
	}
}

/* The kernel's own memory in KiB, by the line of /proc/meminfo that begins with `name`. */
static void tell_memory(const char *when, const char *name)
{
	word length = all_of("/proc/meminfo", bytes, sizeof(bytes)), at = 0, amount = 0, next;

	while (at < length) {
		for (next = 0; name[next] && bytes[at + next] == name[next]; next++)
			;
		if (!name[next])
			break;
		while (at < length && bytes[at++] != '\n')
			;
	}
	for (at += next; at < length && bytes[at] != '\n'; at++)
		if (bytes[at] >= '0' && bytes[at] <= '9')
			amount = amount * 10 + (word)(bytes[at] - '0');
	put("labels: cost: KiB of ");
	put(name);
	put(" ");
	put(when);
	put(" ");
	put_number(amount);
	say();
}

/* The shortest of some turns: what else runs only makes one longer. */
static void cost(int with_policy)
{
	static const char *const names[] = { "getppid", "read of a byte", "stat", "open and close",
					     "a byte through a socket" };
	char path[] = "/distribution/files/0000";
	word at, turn;
	long file;
	int two[2];

	write_to("/distribution/allowed", READ_WRITE | MADE, "a", 1);
	if (with_policy) {
		load_policy();
		enforce();
	}
	all_of("/sys/kernel/security/lsm", bytes, sizeof(bytes));
	put("labels: cost: modules ");
	put(bytes);
	put(with_policy ? " with a policy" : "");
	say();
	file = must(call(OPENAT, AT_CWD, (long)"/distribution/allowed", READ_ONLY, 0, 0), "the file");
	must(call(SOCKETPAIR, 1, 1, 0, (long)two, 0), "a pair of sockets");
	for (at = 0; at < sizeof(names) / sizeof(names[0]); at++) {
		word best = ~0ul;

		for (turn = 0; turn < TURNS; turn++) {
			word left, from = now(), took;

			for (left = TIMES; left; left--)
				one((int)at, file, two);
			took = now() - from;
			if (took < best)
				best = took;
		}
		put("labels: cost: ns of ");
		put(names[at]);
		put(" ");
		put_number(best / TIMES);
		say();
	}

	tell_memory("at rest", "Slab:");
	tell_memory("at rest", "Percpu:");
	tell_memory("at rest", "VmallocUsed:");
	must(call(MKDIRAT, AT_CWD, (long)"/distribution/files", 0755, 0, 0), "a folder");
	for (at = 0; at < FILES; at++) {
		word digit, rest = at;

		for (digit = sizeof(path) - 2; digit > sizeof(path) - 6; digit--, rest /= 10)
			path[digit] = (char)('0' + rest % 10);
		write_to(path, READ_WRITE | MADE, "", 0);
	}
	tell_memory("with 4000 files known", "Slab:");
}

void begin(word *start);
void begin(word *start)
{
	char **arguments = (char **)(start + 1);

	if (start[0] > 1 && same(arguments[1], "android"))
		android();
	must(call(MKDIRAT, AT_CWD, (long)"/proc", 0755, 0, 0), "/proc");
	must(call(MOUNT, (long)"proc", (long)"/proc", (long)"proc", 0, 0), "/proc");
	place("/sys", "sysfs");
	must(call(MOUNT, (long)"securityfs", (long)"/sys/kernel/security", (long)"securityfs", 0, 0),
	     "/sys/kernel/security");
	place("/distribution", "tmpfs");
	if (start[0] > 1 && same(arguments[1], "cost")) {
		int with_policy = start[0] > 2 && same(arguments[2], "policy");

		if (with_policy)
			must(call(MOUNT, (long)"selinuxfs", (long)"/sys/fs/selinux", (long)"selinuxfs", 0, 0),
			     "/sys/fs/selinux");
		cost(with_policy);
	} else {
		must(call(MOUNT, (long)"selinuxfs", (long)"/sys/fs/selinux", (long)"selinuxfs", 0, 0),
		     "SELinux is not at work");
		test();
	}
	power_off();
}
