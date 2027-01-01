// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Time: the kernel's clock, its timer and its delays all come from the host's clock.
 *
 * The kernel's monotonic clock reads what the host's monotonic clock reads, from the first
 * moment on: where the host's kernel answers a guest process's clock_gettime itself (a Linux
 * host), and the process then waits on a deadline of this kernel's, the two clocks must agree to
 * the nanosecond, or a later reading could come out earlier. Timekeeping starts on the host's
 * clock (clocksource_default_clock), from a reading taken with the time of day
 * (read_persistent_wall_and_boot_offset), and that very reading is where the clock begins
 * counting.
 *
 * Programs read the time without this kernel, from the page of the vDSO (vdso/), where they can
 * read what the kernel does:
 *
 * - The processor's own counter, where the host vouches that a guest thread's code reads the
 *   one the host does, or one a known little behind it (counter_frequency, counter_slack).
 *   Timekeeping goes over to it as to any better clock, and off it again while the computer
 *   sleeps, after which the counter may stand elsewhere: a program that reads the time then makes
 *   the system call.
 * - The host's own function for its monotonic clock, where the host's kernel runs the guest's
 *   code itself (host_clock).
 *
 * Elsewhere they make the system call for the clocks that count between the kernel's ticks.
 *
 * The scheduler's clock is the host's as well (sched_clock). It tells how long a task ran and waited,
 * and how long a writer goes on trying for a lock that readers hold.
 */

#include <linux/clockchips.h>
#include <linux/clocksource.h>
#include <linux/cpumask.h>
#include <linux/delay.h>
#include <linux/init.h>
#include <linux/jiffies.h>
#include <linux/math64.h>
#include <linux/percpu.h>
#include <linux/sched.h>
#include <linux/sched/clock.h>
#include <linux/time.h>
#include <linux/timekeeping.h>
#include <linux/workqueue.h>
#include <vdso/datapage.h>

#include <asm/carries.h>
#include <asm/direct.h>
#include <asm/door.h>
#include <asm/host.h>
#include <asm/inside.h>
#include <asm/pass.h>
#include <asm/processor.h>
#include <asm/spent.h>
#include <asm/vdso/gettimeofday.h>

/* What the host's clock said as the kernel began. */
static u64 hosted_began;
/* Whether the scheduler's clock is the kernel's monotonic one: see sched_clock(). */
static bool reads_monotonic __ro_after_init;

void __init hosted_clock_begins(void)
{
	hosted_began = hosted_host->clock();
}

/*
 * Nanoseconds since the kernel began. The kernel's own (kernel/sched/clock.c) counts the ticks of
 * jiffies instead: it stands still for 4 milliseconds, in which no task seems to run, and then gives
 * all of them to the one that runs just then.
 *
 * Every wake of a task reads it. Where the kernel's code also runs in the compartments, which it would
 * leave for the host's clock each time, it is the monotonic clock instead, which began at a reading of
 * the host's and takes no lock here. It is the same one in both places, as a processor's readings
 * follow one another.
 */
notrace unsigned long long sched_clock(void)
{
	if (reads_monotonic)
		return ktime_get_mono_fast_ns() - hosted_began;
	return hosted_host->clock() - hosted_began;
}

/*
 * The reading the time of day was taken with, until timekeeping starts from it: the first read
 * of the clock is then that reading itself, so the monotonic clock begins exactly where the
 * host's stood. 0 once taken.
 */
static u64 first_reading;

/* The clock counts nanoseconds, so it runs at one tick a nanosecond. */
static u64 hosted_clock_read(struct clocksource *clock)
{
	u64 first = READ_ONCE(first_reading);

	if (unlikely(first)) {
		WRITE_ONCE(first_reading, 0);
		return first;
	}
	return hosted_host->clock();
}

static struct clocksource hosted_clock = {
	.name	= "host",
	.rating	= 300,
	.read	= hosted_clock_read,
	.mask	= CLOCKSOURCE_MASK(64),
	.flags	= CLOCK_SOURCE_IS_CONTINUOUS,
};

#ifndef CONFIG_HOSTED_ARM64
/* The counter in the kernel's process, which is the host's. */
static __always_inline u64 hosted_counter_outside(void)
{
	u32 low, high;

	/* Not before what comes before it: a time that was read earlier is never later. */
	asm volatile("lfence\n\trdtsc" : "=a" (low), "=d" (high) : : "memory");
	return (u64)high << 32 | low;
}
#endif

/*
 * The counter in a program's compartment, as the program reads it. HOSTED_NO_CYCLES elsewhere, and where
 * the host does not say that it is one with its own.
 */
static u64 hosted_counter_inside(void)
{
	if (!hosted_host->counter_frequency || !hosted_is_inside())
		return HOSTED_NO_CYCLES;
#ifdef CONFIG_HOSTED_WASM
	return HOSTED_NO_CYCLES;
#elif defined(CONFIG_HOSTED_ARM64)
	return hosted_direct_counter(HOSTED_DIRECT_TOLD);
#else
	return hosted_vdso_counter(vdso_k_time_data);
#endif
}

#ifdef CONFIG_HOSTED_TEST_SPENT
/*
 * Not a clock's reading: it does not leave the compartment when that does not know how its counter goes
 * with the host's.
 */
u64 hosted_spent_counter(void)
{
	u64 cycles;

	if (hosted_is_inside()) {
		cycles = hosted_counter_inside();
		return cycles == HOSTED_NO_CYCLES ? 0 : cycles;
	}
	if (!hosted_host->counter_frequency)
		return 0;
#ifdef CONFIG_HOSTED_ARM64
	return hosted_host->counter();
#else
	return hosted_counter_outside();
#endif
}
#endif

#ifdef CONFIG_HOSTED_TEST_SPENT
static DEFINE_PER_CPU(u64, clock_reads);

u64 hosted_clock_reads(void)
{
	unsigned int cpu;
	u64 all = 0;

	for_each_possible_cpu(cpu)
		all += READ_ONCE(per_cpu(clock_reads, cpu));
	return all;
}
#endif

/* The counter as a guest's program reads it (asm/vdso/gettimeofday.h). */
static u64 hosted_counter_read(struct clocksource *clock)
{
#ifdef CONFIG_HOSTED_TEST_SPENT
	/* The clock is read with every kind of lock held, so nothing here may take one. */
	raw_cpu_inc(clock_reads);
#endif
#ifdef CONFIG_HOSTED_ARM64
	u64 cycles = hosted_counter_inside();

	return cycles != HOSTED_NO_CYCLES ? cycles : hosted_host->counter();
#else
	/*
	 * In a program's compartment it is the counter that the program reads. Where its processor does
	 * not say how that one stands to the host's, the kernel's process reads the host's.
	 */
	if (hosted_is_inside()) {
		u64 cycles = hosted_vdso_counter(vdso_k_time_data);

		if (likely(cycles != HOSTED_NO_CYCLES))
			return cycles;
		WRITE_ONCE(hosted_door_here()->clock, 1);
		hosted_go_outside();
	}
	return hosted_counter_outside();
#endif
}

/* Under the name the processor's Linux gives it, which programs look for. */
static struct clocksource hosted_counter = {
#ifdef CONFIG_HOSTED_ARM64
	.name		 = "arch_sys_counter",
#else
	.name		 = "tsc",
#endif
	.rating		 = 400,
	.read		 = hosted_counter_read,
	.mask		 = CLOCKSOURCE_MASK(64),
	.flags		 = CLOCK_SOURCE_IS_CONTINUOUS,
	.vdso_clock_mode = VDSO_CLOCKMODE_COUNTER,
};

/* Whether hosted_counter is among the kernel's clocks: the work's below, and the start's. */
static bool counter_used;

static void counter_use(unsigned long state)
{
	unsigned long frequency = hosted_host->counter_frequency;

	/* No program looks at it before a clock that reads the counter is on the page. */
	WRITE_ONCE(vdso_k_time_data->arch_data.epoch, lower_32_bits(state));
	WRITE_ONCE(vdso_k_time_data->arch_data.slack, hosted_host->counter_slack);
	/* A clock's frequency is given in 32 bits: in tens of hertz, one of up to 42 GHz fits. */
	if (frequency > U32_MAX)
		__clocksource_register_scale(&hosted_counter, 10, frequency / 10);
	else
		__clocksource_register_scale(&hosted_counter, 1, frequency);
	counter_used = true;
}

/*
 * The computer goes to sleep, or woke. The counter is left before the first and taken up again
 * after the second, with the new count of sleeps, which only a guest's processor whose counter
 * the host looked at since then gives: any other makes the system call. The time itself goes on
 * from one clock to the other as when a clock is chosen by hand.
 */
static void counter_changed(struct work_struct *work)
{
	unsigned long state = hosted_host->counter_state();
	bool rests = state & HOSTED_COUNTER_RESTS;

	if (counter_used &&
	    (rests || lower_32_bits(state) != vdso_k_time_data->arch_data.epoch)) {
		if (clocksource_unregister(&hosted_counter)) {
			pr_warn("time: the processor's counter could not be left\n");
			return;
		}
		counter_used = false;
	}
	if (rests)
		hosted_host->counter_left(state);
	else if (!counter_used)
		counter_use(state);
}
static DECLARE_WORK(counter_work, counter_changed);

void hosted_clock_interrupt(void)
{
	queue_work(system_highpri_wq, &counter_work);
}

static u64 in_counts(u64 nanoseconds)
{
	return mul_u64_u64_div_u64(nanoseconds, hosted_host->counter_frequency, NSEC_PER_SEC);
}

/* The tick after the time that a processor asked for last, and the counter's reading then. */
struct next_tick {
	ktime_t at;
	u64 due;
};
static DEFINE_PER_CPU(struct next_tick, next_ticks);

/*
 * What the processor's counter says at `expires`, `nanoseconds` from now, or 0 when the counter says
 * nothing. The host is told what it says at the tick after that (HOSTED_ASKS_FIRST). It sleeps until
 * then when it finds a program running, before the program's processor asks for the tick. Two readings of
 * the counter say the same moment a little differently, so the tick is asked for as the host was told it,
 * and is then no earlier than what the host sleeps until.
 */
static u64 due_by_counter(unsigned long *asks, ktime_t expires, unsigned long nanoseconds)
{
	struct next_tick *next = this_cpu_ptr(&next_ticks);
	unsigned long *said = &asks[HOSTED_ASKS_FIRST + hosted_host->processors + hosted_this_cpu];
	u64 tick = READ_ONCE(asks[HOSTED_ASKS_TICK]);
	u64 now = HOSTED_NO_CYCLES, due, asked, late;
	u32 rest;

	/* Every tick is at a multiple of its length (tick_init_jiffy_update). */
	if (nanoseconds <= 3600 * NSEC_PER_SEC) {
		now = hosted_counter_inside();
#ifndef CONFIG_HOSTED_ARM64
		if (hosted_host->counter_frequency && !hosted_is_inside())
			now = hosted_counter_outside();
#endif
	}
	if (now == HOSTED_NO_CYCLES) {
		next->due = 0;
		WRITE_ONCE(*said, 0);
		return 0;
	}
	due = asked = now + in_counts(nanoseconds);
	if (next->due && expires >= next->at) {
		late = div_u64_rem(expires - next->at, TICK_NSEC, &rest);
		/* A counter that stands elsewhere since, as after the computer's sleep, says another time. */
		if (!rest && abs_diff(next->due + late * tick, due) < tick)
			asked = next->due + late * tick;
	}
	div_u64_rem(expires, TICK_NSEC, &rest);
	next->at = expires + (TICK_NSEC - rest);
	next->due = due + in_counts(TICK_NSEC - rest);
	WRITE_ONCE(*said, next->due);
	return asked;
}

/*
 * In a compartment a call of the host's is the way out. The host sleeps until some processor's time in
 * any case, and finds a word for a later one, or for none, as it wakes. False when it has to be called,
 * for a time before that or because the counter says nothing. `due` is by the counter, or 1 for none.
 * Called with interrupts off.
 */
static bool asked_by_word(unsigned long *asks, u64 due)
{
	if (!due || !hosted_is_inside())
		return false;
	WRITE_ONCE(asks[HOSTED_ASKS_FIRST + hosted_this_cpu], due);
	/* The host writes the first word and then reads this one. */
	smp_mb();
	return due == 1 || due >= READ_ONCE(asks[0]);
}

/*
 * The time is before what the host sleeps until, and is in its word: all that is left to do is to wake it, which
 * the program's process does as for a processor. A task that sleeps and wakes in its compartment starts its
 * processor's tick again each time, and would leave for that. False when the host is to be called.
 */
static bool rings_timer(u64 due)
{
#ifdef CONFIG_HOSTED_DOOR
	return due && hosted_host->carries && hosted_is_inside() &&
	       hosted_ring(hosted_host->carries);
#else
	return false;
#endif
}

/*
 * Each processor has its timer, which goes off once, when that processor asks. Nothing ticks
 * by itself, so a kernel with nothing to do asks for nothing and the host process sleeps.
 */
static int hosted_timer_next(unsigned long nanoseconds, struct clock_event_device *timer)
{
	unsigned long *asks = hosted_host->timer_asks;

	u64 due = asks ? due_by_counter(asks, timer->next_event, nanoseconds) : 0;

	if (!asked_by_word(asks, due) && !rings_timer(due))
		hosted_host->timer(nanoseconds);
	return 0;
}

static int hosted_timer_off(struct clock_event_device *timer)
{
	unsigned long *asks = hosted_host->timer_asks;

	if (!asks || !asked_by_word(asks, 1))
		hosted_host->timer(0);
	return 0;
}

static DEFINE_PER_CPU(struct clock_event_device, hosted_timer);

void hosted_timer_interrupt(void)
{
	struct clock_event_device *timer = this_cpu_ptr(&hosted_timer);

	timer->event_handler(timer);
	hosted_limits_tick();
}

/* Called on processor `cpu` itself: the host's timer is the calling processor's. */
void hosted_timer_start(unsigned int cpu)
{
	struct clock_event_device *timer = per_cpu_ptr(&hosted_timer, cpu);

	timer->name = "host";
	timer->features = CLOCK_EVT_FEAT_ONESHOT;
	timer->rating = 300;
	timer->set_next_event = hosted_timer_next;
	timer->set_state_shutdown = hosted_timer_off;
	timer->cpumask = cpumask_of(cpu);
	clockevents_config_and_register(timer, NSEC_PER_SEC, 1000, LONG_MAX);
}

/*
 * The time of day the kernel begins with. A guest process compares it with the times of the
 * host's files, and with what certificates say.
 */
void read_persistent_clock64(struct timespec64 *now)
{
	*now = ns_to_timespec64(hosted_host->wall_clock());
}

/*
 * The time of day, and the monotonic clock as the host's reads at the same moment: the
 * kernel's monotonic clock is set to that reading, and timekeeping counts from it.
 */
void __init read_persistent_wall_and_boot_offset(struct timespec64 *wall_time,
						 struct timespec64 *boot_offset)
{
	u64 now = hosted_host->clock();

	read_persistent_clock64(wall_time);
	*boot_offset = ns_to_timespec64(now);
	WRITE_ONCE(first_reading, now);
}

/* Timekeeping runs on the host's clock from its start, not on jiffies first. */
struct clocksource * __init clocksource_default_clock(void)
{
	/* Every program has the host's function as far before the vDSO's pages (mm/host.c). */
	if (hosted_host->host_clock) {
		vdso_k_time_data->arch_data.host_clock = hosted_host->host_clock;
		hosted_clock.vdso_clock_mode = VDSO_CLOCKMODE_HOST;
	}
	__clocksource_update_freq_hz(&hosted_clock, NSEC_PER_SEC);
	return &hosted_clock;
}

void __init time_init(void)
{
	/*
	 * A delay is measured on the clock (__delay below), in nanoseconds, so one "loop" is
	 * one nanosecond and there is nothing to calibrate.
	 */
	lpj_fine = NSEC_PER_SEC / HZ;

	clocksource_register_hz(&hosted_clock, NSEC_PER_SEC);
	if (hosted_host->counter_frequency) {
		unsigned long state = hosted_host->counter_state();

		if (!(state & HOSTED_COUNTER_RESTS))
			counter_use(state);
	}
	reads_monotonic = hosted_inside_window;
	if (hosted_host->timer_asks)
		WRITE_ONCE(hosted_host->timer_asks[HOSTED_ASKS_TICK], in_counts(TICK_NSEC));

	hosted_timer_start(0);
}

/* Waits that many nanoseconds, by the host's clock. */
void __delay(unsigned long loops)
{
	unsigned long until = hosted_host->clock() + loops;

	while ((long)(hosted_host->clock() - until) < 0)
		cpu_relax();
}

/* xloops is the delay in units of 2^-32 seconds times HZ-less loops, as the kernel scales it. */
void __const_udelay(unsigned long xloops)
{
	__delay(mul_u64_u64_shr(xloops, (u64)loops_per_jiffy * HZ, 32));
}

void __udelay(unsigned long microseconds)
{
	__const_udelay(microseconds * 0x10c7UL);
}
