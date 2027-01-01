// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * BPF's programs as x86-64 code.
 *
 * The kernel's code is code of the host process, and so is what this makes. Each register of
 * BPF is one of the processor's, chosen so that a call of the kernel's own functions finds
 * the arguments where C has them and gets back the four registers a call must keep.
 *
 * A program is gone through twice: once to learn where the code of each instruction begins,
 * and once to write it. So what an instruction becomes never depends on an address: jumps
 * hold 32 bits of distance and calls 64 bits of address, always.
 *
 * The pages with the code can be read and run, and not written. The kernel writes the code at
 * the pages' other address, where all of its memory is.
 */

#include <linux/bpf.h>
#include <linux/filter.h>
#include <linux/kernel.h>
#include <linux/minmax.h>
#include <linux/mm.h>
#include <linux/random.h>
#include <linux/slab.h>
#include <linux/uaccess.h>
#include <linux/vmalloc.h>

#include <asm/pgtable.h>

#include <asm/branches.h>

#include "bpf_jit.h"

/* The processor's registers, by their numbers in its instructions. */
enum native {
	N_AX, N_CX, N_DX, N_BX, N_SP, N_BP, N_SI, N_DI,
	N_R8, N_R9, N_R10, N_R11, N_R12, N_R13, N_R14, N_R15,
};

/* These two hold nothing of BPF's between one instruction and the next. */
#define SPARE	N_R11
#define SPARE2	N_R9

static const u8 native_of[] = {
	[BPF_REG_0]	= N_AX,
	[BPF_REG_1]	= N_DI,
	[BPF_REG_2]	= N_SI,
	[BPF_REG_3]	= N_DX,
	[BPF_REG_4]	= N_CX,
	[BPF_REG_5]	= N_R8,
	[BPF_REG_6]	= N_BX,
	[BPF_REG_7]	= N_R13,
	[BPF_REG_8]	= N_R14,
	[BPF_REG_9]	= N_R15,
	[BPF_REG_FP]	= N_BP,
	[BPF_REG_AX]	= N_R10,
};

/* Opcodes of the processor, two bytes long when they begin with 0f. */
#define OP_ADD		0x01
#define OP_OR		0x09
#define OP_AND		0x21
#define OP_SUB		0x29
#define OP_XOR		0x31
#define OP_CMP		0x39
#define OP_MOVSXD	0x63
#define OP_IMM32	0x81
#define OP_IMM8		0x83
#define OP_TEST		0x85
#define OP_XCHG		0x87
#define OP_STORE8	0x88
#define OP_STORE	0x89
#define OP_LOAD		0x8b
#define OP_LEA		0x8d
#define OP_SHIFT_IMM	0xc1
#define OP_STORE_IMM8	0xc6
#define OP_STORE_IMM	0xc7
#define OP_SHIFT_CL	0xd3
#define OP_UNARY	0xf7
#define OP_IMUL		0x0faf
#define OP_CMPXCHG	0x0fb1
#define OP_MOVZX8	0x0fb6
#define OP_MOVZX16	0x0fb7
#define OP_MOVSX8	0x0fbe
#define OP_MOVSX16	0x0fbf
#define OP_XADD		0x0fc1

/* What the same opcode does is told by where a register's number goes otherwise. */
#define EXT_IMM_ADD	0
#define EXT_IMM_OR	1
#define EXT_IMM_AND	4
#define EXT_IMM_SUB	5
#define EXT_IMM_XOR	6
#define EXT_IMM_CMP	7
#define EXT_ROR		1
#define EXT_SHL		4
#define EXT_SHR		5
#define EXT_SAR		7
#define EXT_TEST	0
#define EXT_NEG		3
#define EXT_DIV		6
#define EXT_IDIV	7

/* The conditions of the processor's jumps. */
#define CC_B	0x2
#define CC_AE	0x3
#define CC_E	0x4
#define CC_NE	0x5
#define CC_BE	0x6
#define CC_A	0x7
#define CC_L	0xc
#define CC_GE	0xd
#define CC_LE	0xe
#define CC_G	0xf

#define LOCK	0xf0
#define SIZE16	0x66

static void put(struct jit *jit, u64 bytes, unsigned int count)
{
	if (jit->out) {
		unsigned int byte;

		for (byte = 0; byte < count; byte++)
			jit->out[jit->at + byte] = bytes >> (8 * byte);
	}
	jit->at += count;
}

static void put_op(struct jit *jit, bool wide, u32 op, u8 reg, u8 rm)
{
	u8 rex = 0x40 | (wide << 3) | ((reg >> 3) << 2) | (rm >> 3);
	/* Without the prefix, a byte of some registers is another register's second byte. */
	bool byte = op == OP_STORE8 || op == OP_MOVZX8 || op == OP_MOVSX8;

	if (rex != 0x40 || byte)
		put(jit, rex, 1);
	if (op > 0xff)
		put(jit, op >> 8, 1);
	put(jit, op & 0xff, 1);
}

/* An instruction on two registers. `rm` is the one that most instructions write. */
static void op_regs(struct jit *jit, bool wide, u32 op, u8 reg, u8 rm)
{
	put_op(jit, wide, op, reg, rm);
	put(jit, 0xc0 | ((reg & 7) << 3) | (rm & 7), 1);
}

/* An instruction on a register and the memory at `base` + `disp`. */
static void op_mem(struct jit *jit, u8 prefix, bool wide, u32 op, u8 reg, u8 base, s32 disp)
{
	bool near = disp >= -128 && disp <= 127;

	if (prefix)
		put(jit, prefix, 1);
	put_op(jit, wide, op, reg, base);
	put(jit, (near ? 0x40 : 0x80) | ((reg & 7) << 3) | (base & 7), 1);
	/* The stack pointer's number in this place means that one more byte follows. */
	if ((base & 7) == N_SP)
		put(jit, 0x24, 1);
	put(jit, disp, near ? 1 : 4);
}

static void op_imm(struct jit *jit, bool wide, u8 ext, u8 rm, s32 imm)
{
	bool small = imm >= -128 && imm <= 127;

	op_regs(jit, wide, small ? OP_IMM8 : OP_IMM32, ext, rm);
	put(jit, imm, small ? 1 : 4);
}

/* Half a register's move clears its other half, so it is never left out. */
static void mov(struct jit *jit, bool wide, u8 to, u8 from)
{
	if (!wide || to != from)
		op_regs(jit, wide, OP_STORE, from, to);
}

static void mov_imm(struct jit *jit, bool wide, u8 to, s32 imm)
{
	if (wide && imm < 0) {
		op_regs(jit, true, OP_STORE_IMM, 0, to);
	} else {
		if (to >> 3)
			put(jit, 0x41, 1);
		put(jit, 0xb8 | (to & 7), 1);
	}
	put(jit, imm, 4);
}

static void mov_imm64(struct jit *jit, u8 to, u64 imm)
{
	put(jit, 0x48 | (to >> 3), 1);
	put(jit, 0xb8 | (to & 7), 1);
	put(jit, imm, 8);
}

static void push(struct jit *jit, u8 reg)
{
	if (reg >> 3)
		put(jit, 0x41, 1);
	put(jit, 0x50 | (reg & 7), 1);
}

static void pop(struct jit *jit, u8 reg)
{
	if (reg >> 3)
		put(jit, 0x41, 1);
	put(jit, 0x58 | (reg & 7), 1);
}

/*
 * This code is too far from the kernel's for a jump to the functions that the kernel's own branches go by
 * (asm/branches.h). Where the processor may foresee one, it goes by no instruction that is foreseen.
 */
static bool plain_branches(void)
{
	return hosted_branches[0] == HOSTED_BRANCHES_PLAIN;
}

/* Whether a return is the processor's own, as it is in the kernel's functions for the same processor. */
static bool plain_returns(void)
{
	return plain_branches() || hosted_branches[0] == HOSTED_BRANCHES_UNFORESEEN;
}

/* What follows is in the upper half of a cache line. The code begins where one does. */
static void to_upper_half(struct jit *jit)
{
	while (!(jit->at & 32))
		put(jit, 0x90, 1);			/* nop */
}

/* A far return to the address in a register, with the selector that the code has. */
static void go_far(struct jit *jit, u8 to)
{
	push(jit, to);
	push(jit, to);
	put(jit, 0x08244c8c, 4);			/* mov %cs, 8(%rsp) */
	put(jit, 0xcb48, 2);				/* lretq: selects_here() in kernel/door_x86_64.c knows it */
	put(jit, 0xcc, 1);				/* int3 */
}

/* To the address in a register, where that is not to be foreseen: as BRANCH in lib/branches_x86_64.S. */
static void go_unforeseen(struct jit *jit, u8 to)
{
	if (!plain_returns()) {
		go_far(jit, to);
		return;
	}
	put(jit, 0xe8, 1);				/* call 1f */
	put(jit, 7, 4);
	put(jit, 0x90f3, 2);				/* 2: pause */
	put(jit, 0xe8ae0f, 3);				/* lfence */
	put(jit, 0xf9eb, 2);				/* jmp 2b */
	op_mem(jit, 0, true, OP_STORE, to, N_SP, 0);	/* 1: mov to, (%rsp) */
	put(jit, 0xc3, 1);				/* ret */
	put(jit, 0xcc, 1);				/* int3 */
}

/* A jump, on a condition or always (`cc` below 0), to a place in the code. */
static void jump(struct jit *jit, int cc, u32 to)
{
	if (cc < 0)
		put(jit, 0xe9, 1);
	else
		put(jit, 0x800f | (cc << 8), 2);
	put(jit, to - (jit->at + 4), 4);
}

/* A jump on a condition to a place that comes later: `land` says that it is here. */
static u32 jump_ahead(struct jit *jit, int cc)
{
	jump(jit, cc, 0);
	return jit->at;
}

static void land(struct jit *jit, u32 from)
{
	struct jit distance = { .out = jit->out, .at = from - 4 };

	put(&distance, jit->at - from, 4);
}

static void call(struct jit *jit, u64 function)
{
	u32 over, far;

	mov_imm64(jit, N_AX, function);
	if (plain_branches()) {
		to_upper_half(jit);
		put(jit, 0xd0ff, 2);			/* call *%rax */
		return;
	}
	over = jump_ahead(jit, -1);
	far = jit->at;
	go_unforeseen(jit, N_AX);
	land(jit, over);
	put(jit, 0xe8, 1);				/* call */
	put(jit, far - (jit->at + 4), 4);
}

/*
 * A program's stack, from its caller's on: the caller's frame pointer, which its own points
 * at, BPF's stack below that, the registers a function keeps for its caller, and how many
 * programs jumped to one another in place of returning. That count comes in a register: 0
 * from the kernel, and a program that jumps to this one enters after that instruction.
 */
#define JUMPED_IN	2

static void enter(struct jit *jit)
{
	u32 stack = round_up(jit->prog->aux->stack_depth, 16);

	put(jit, 0xc031, JUMPED_IN);			/* xor %eax, %eax */
	push(jit, N_BP);
	mov(jit, true, N_BP, N_SP);
	/* What follows is five registers: with these eight bytes, calls find a stack in line. */
	op_imm(jit, true, EXT_IMM_SUB, N_SP, stack + 8);
	push(jit, N_BX);
	push(jit, N_R13);
	push(jit, N_R14);
	push(jit, N_R15);
	push(jit, N_AX);
}

static void put_back(struct jit *jit)
{
	op_imm(jit, true, EXT_IMM_ADD, N_SP, 8);
	pop(jit, N_R15);
	pop(jit, N_R14);
	pop(jit, N_R13);
	pop(jit, N_BX);
	put(jit, 0xc9, 1);				/* leave */
}

static void leave(struct jit *jit)
{
	put_back(jit);
	if (!plain_returns()) {
		pop(jit, SPARE);
		go_far(jit, SPARE);
		return;
	}
	to_upper_half(jit);
	put(jit, 0xc3, 1);				/* ret */
	put(jit, 0xcc, 1);				/* int3 */
}

/*
 * Goes on in the program that a map has at an index, in place of this one, with the same
 * context (the first argument). Without one there, or after too many, this one goes on.
 */
static void tail_call(struct jit *jit)
{
	u8 map = native_of[BPF_REG_2], index = native_of[BPF_REG_3];
	u32 outside, many, none;

	mov(jit, false, index, index);
	op_mem(jit, 0, false, OP_CMP, index, map, offsetof(struct bpf_array, map.max_entries));
	outside = jump_ahead(jit, CC_BE);
	op_mem(jit, 0, false, OP_LOAD, N_AX, N_SP, 0);
	op_imm(jit, false, EXT_IMM_CMP, N_AX, MAX_TAIL_CALL_CNT);
	many = jump_ahead(jit, CC_AE);
	op_imm(jit, false, EXT_IMM_ADD, N_AX, 1);
	op_mem(jit, 0, false, OP_STORE, N_AX, N_SP, 0);
	put(jit, 0xd69c8b4c, 4);			/* mov ptrs(%rsi,%rdx,8), %r11 */
	put(jit, offsetof(struct bpf_array, ptrs), 4);
	op_regs(jit, true, OP_TEST, SPARE, SPARE);
	none = jump_ahead(jit, CC_E);
	op_mem(jit, 0, true, OP_LOAD, SPARE, SPARE, offsetof(struct bpf_prog, bpf_func));
	op_imm(jit, true, EXT_IMM_ADD, SPARE, JUMPED_IN);
	put_back(jit);
	if (plain_branches()) {
		to_upper_half(jit);
		put(jit, 0xe3ff41, 3);			/* jmp *%r11 */
	} else {
		go_unforeseen(jit, SPARE);
	}
	land(jit, outside);
	land(jit, many);
	land(jit, none);
}

/* The processor takes a count that is not a constant from one register only (%cl). */
static void shift(struct jit *jit, bool wide, u8 ext, u8 to, u8 count)
{
	if (count == N_CX) {
		op_regs(jit, wide, OP_SHIFT_CL, ext, to);
	} else if (to == N_CX) {
		mov(jit, true, SPARE, N_CX);
		mov(jit, false, N_CX, count);
		op_regs(jit, wide, OP_SHIFT_CL, ext, SPARE);
		mov(jit, true, N_CX, SPARE);
	} else {
		mov(jit, true, SPARE, N_CX);
		mov(jit, false, N_CX, count);
		op_regs(jit, wide, OP_SHIFT_CL, ext, to);
		mov(jit, true, N_CX, SPARE);
	}
}

/* The processor divides one pair of registers, by what is in SPARE here. */
static void divide(struct jit *jit, bool wide, bool is_signed, bool rest, u8 to)
{
	if (to != N_AX)
		push(jit, N_AX);
	if (to != N_DX)
		push(jit, N_DX);
	mov(jit, true, N_AX, to);
	if (is_signed) {
		if (wide)
			put(jit, 0x48, 1);
		put(jit, 0x99, 1);			/* cltd, or cqto */
	} else {
		put(jit, 0xd231, 2);			/* xor %edx, %edx */
	}
	op_regs(jit, wide, OP_UNARY, is_signed ? EXT_IDIV : EXT_DIV, SPARE);
	mov(jit, wide, SPARE, rest ? N_DX : N_AX);
	if (to != N_DX)
		pop(jit, N_DX);
	if (to != N_AX)
		pop(jit, N_AX);
	mov(jit, true, to, SPARE);
}

/* The low `bits` of a register in the other order of bytes, and nothing above them. */
static bool swap_bytes(struct jit *jit, u8 reg, s32 bits)
{
	switch (bits) {
	case 16:
		put(jit, SIZE16, 1);
		op_regs(jit, false, OP_SHIFT_IMM, EXT_ROR, reg);
		put(jit, 8, 1);
		op_regs(jit, false, OP_MOVZX16, reg, reg);
		return true;
	case 32:
	case 64:
		if (bits == 64 || reg >> 3)
			put(jit, 0x40 | ((bits == 64) << 3) | (reg >> 3), 1);
		put(jit, 0xc80f | ((reg & 7) << 8), 2);
		return true;
	}
	return false;
}

static bool cut(struct jit *jit, u8 reg, s32 bits)
{
	switch (bits) {
	case 16:
		op_regs(jit, false, OP_MOVZX16, reg, reg);
		return true;
	case 32:
		mov(jit, false, reg, reg);
		return true;
	case 64:
		return true;
	}
	return false;
}

static bool arithmetic(struct jit *jit, const struct bpf_insn *insn)
{
	static const u8 ops[] = {
		[BPF_ADD >> 4] = OP_ADD, [BPF_SUB >> 4] = OP_SUB, [BPF_AND >> 4] = OP_AND,
		[BPF_OR >> 4] = OP_OR, [BPF_XOR >> 4] = OP_XOR,
	};
	static const u8 exts[] = {
		[BPF_ADD >> 4] = EXT_IMM_ADD, [BPF_SUB >> 4] = EXT_IMM_SUB,
		[BPF_AND >> 4] = EXT_IMM_AND, [BPF_OR >> 4] = EXT_IMM_OR,
		[BPF_XOR >> 4] = EXT_IMM_XOR, [BPF_LSH >> 4] = EXT_SHL,
		[BPF_RSH >> 4] = EXT_SHR, [BPF_ARSH >> 4] = EXT_SAR,
	};
	bool wide = BPF_CLASS(insn->code) == BPF_ALU64;
	bool from_reg = BPF_SRC(insn->code) == BPF_X;
	u8 op = BPF_OP(insn->code);
	u8 to = native_of[insn->dst_reg], from = native_of[insn->src_reg];

	switch (op) {
	case BPF_ADD:
	case BPF_SUB:
	case BPF_AND:
	case BPF_OR:
	case BPF_XOR:
		if (from_reg)
			op_regs(jit, wide, ops[op >> 4], from, to);
		else
			op_imm(jit, wide, exts[op >> 4], to, insn->imm);
		return true;
	case BPF_MUL:
		if (!from_reg)
			mov_imm(jit, wide, SPARE, insn->imm);
		op_regs(jit, wide, OP_IMUL, to, from_reg ? from : SPARE);
		return true;
	case BPF_LSH:
	case BPF_RSH:
	case BPF_ARSH:
		if (from_reg) {
			shift(jit, wide, exts[op >> 4], to, from);
			return true;
		}
		op_regs(jit, wide, OP_SHIFT_IMM, exts[op >> 4], to);
		put(jit, insn->imm, 1);
		return true;
	case BPF_DIV:
	case BPF_MOD:
		if (from_reg)
			mov(jit, true, SPARE, from);
		else
			mov_imm(jit, wide, SPARE, insn->imm);
		divide(jit, wide, insn->off == 1, op == BPF_MOD, to);
		return true;
	case BPF_NEG:
		op_regs(jit, wide, OP_UNARY, EXT_NEG, to);
		return true;
	case BPF_END:
		/* In the narrow class the bit says to which order, and this one is little. */
		if (wide || from_reg)
			return swap_bytes(jit, to, insn->imm);
		return cut(jit, to, insn->imm);
	case BPF_MOV:
		if (!from_reg) {
			mov_imm(jit, wide, to, insn->imm);
			return true;
		}
		switch (insn->off) {
		case 0:
			mov(jit, wide, to, from);
			return true;
		case 8:
			op_regs(jit, wide, OP_MOVSX8, to, from);
			return true;
		case 16:
			op_regs(jit, wide, OP_MOVSX16, to, from);
			return true;
		case 32:
			op_regs(jit, true, OP_MOVSXD, to, from);
			return wide;
		}
		return false;
	}
	return false;
}

static int condition(u8 op)
{
	switch (op) {
	case BPF_JEQ:	return CC_E;
	case BPF_JNE:
	case BPF_JSET:	return CC_NE;
	case BPF_JGT:	return CC_A;
	case BPF_JGE:	return CC_AE;
	case BPF_JLT:	return CC_B;
	case BPF_JLE:	return CC_BE;
	case BPF_JSGT:	return CC_G;
	case BPF_JSGE:	return CC_GE;
	case BPF_JSLT:	return CC_L;
	case BPF_JSLE:	return CC_LE;
	}
	return -1;
}

static bool go(struct jit *jit, const struct bpf_insn *insn, u32 index)
{
	bool wide = BPF_CLASS(insn->code) == BPF_JMP;
	bool from_reg = BPF_SRC(insn->code) == BPF_X;
	u8 to = native_of[insn->dst_reg], from = native_of[insn->src_reg];
	u8 op = BPF_OP(insn->code);
	u64 function;
	bool fixed;
	int cc;

	switch (op) {
	case BPF_JA:
		jump(jit, -1, jit->start[index + 1 + (wide ? insn->off : insn->imm)]);
		return true;
	case BPF_CALL:
		if (!wide || insn->src_reg == BPF_PSEUDO_KFUNC_CALL ||
		    bpf_jit_get_func_addr(jit->prog, insn, jit->placed, &function, &fixed))
			return false;
		call(jit, function);
		return true;
	case BPF_TAIL_CALL:
		tail_call(jit);
		return true;
	case BPF_EXIT:
		if (index + 1 != jit->prog->len)
			jump(jit, -1, jit->start[jit->prog->len]);
		return true;
	}
	cc = condition(op);
	if (cc < 0)
		return false;
	if (op == BPF_JSET && from_reg) {
		op_regs(jit, wide, OP_TEST, from, to);
	} else if (op == BPF_JSET) {
		op_regs(jit, wide, OP_UNARY, EXT_TEST, to);
		put(jit, insn->imm, 4);
	} else if (from_reg) {
		op_regs(jit, wide, OP_CMP, from, to);
	} else {
		op_imm(jit, wide, EXT_IMM_CMP, to, insn->imm);
	}
	jump(jit, cc, jit->start[index + 1 + insn->off]);
	return true;
}

static bool load(struct jit *jit, u8 size, bool is_signed, u8 to, u8 base, s16 off)
{
	switch (size) {
	case BPF_B:
		op_mem(jit, 0, is_signed, is_signed ? OP_MOVSX8 : OP_MOVZX8, to, base, off);
		return true;
	case BPF_H:
		op_mem(jit, 0, is_signed, is_signed ? OP_MOVSX16 : OP_MOVZX16, to, base, off);
		return true;
	case BPF_W:
		op_mem(jit, 0, is_signed, is_signed ? OP_MOVSXD : OP_LOAD, to, base, off);
		return true;
	case BPF_DW:
		op_mem(jit, 0, true, OP_LOAD, to, base, off);
		return !is_signed;
	}
	return false;
}

static void store(struct jit *jit, u8 size, u8 from, u8 base, s16 off)
{
	op_mem(jit, size == BPF_H ? SIZE16 : 0, size == BPF_DW,
	       size == BPF_B ? OP_STORE8 : OP_STORE, from, base, off);
}

static void store_imm(struct jit *jit, u8 size, s32 imm, u8 base, s16 off)
{
	op_mem(jit, size == BPF_H ? SIZE16 : 0, size == BPF_DW,
	       size == BPF_B ? OP_STORE_IMM8 : OP_STORE_IMM, 0, base, off);
	put(jit, imm, size == BPF_B ? 1 : size == BPF_H ? 2 : 4);
}

/*
 * What a program may read where there may be no memory. `how` is the instruction's size and
 * whether the value has a sign. Where there is none, the value is 0.
 */
static u64 read_maybe(const void *from, u32 how)
{
	union {
		u8 b;
		u16 h;
		u32 w;
		u64 dw;
	} value = { .dw = 0 };
	bool is_signed = BPF_MODE(how) == BPF_PROBE_MEMSX;

	if (copy_from_kernel_nofault(&value, from, bpf_size_to_bytes(BPF_SIZE(how))))
		return 0;
	switch (BPF_SIZE(how)) {
	case BPF_B:
		return is_signed ? (u64)(s8)value.b : value.b;
	case BPF_H:
		return is_signed ? (u64)(s16)value.h : value.h;
	case BPF_W:
		return is_signed ? (u64)(s32)value.w : value.w;
	}
	return value.dw;
}

static void load_maybe(struct jit *jit, const struct bpf_insn *insn)
{
	/* What a call may change and BPF still wants, twice for one to keep the stack in line. */
	static const u8 kept[] = { N_AX, N_DI, N_SI, N_DX, N_CX, N_R8, N_R10, N_R10 };
	int reg;

	for (reg = 0; reg < ARRAY_SIZE(kept); reg++)
		push(jit, kept[reg]);
	op_mem(jit, 0, true, OP_LEA, N_DI, native_of[insn->src_reg], insn->off);
	mov_imm(jit, false, N_SI, insn->code);
	call(jit, (unsigned long)read_maybe);
	mov(jit, true, SPARE, N_AX);
	for (reg = ARRAY_SIZE(kept) - 1; reg >= 0; reg--)
		pop(jit, kept[reg]);
	mov(jit, true, native_of[insn->dst_reg], SPARE);
}

/*
 * Changes memory in one step and gives what was there. The processor does so itself for an
 * addition only: the others are tried until nobody else wrote in between.
 */
static void fetch(struct jit *jit, bool wide, u32 op, u8 from, u8 base, s16 off)
{
	u32 again;

	op_mem(jit, 0, true, OP_LEA, SPARE2, base, off);
	mov(jit, true, SPARE, from);
	push(jit, N_AX);
	push(jit, N_R10);
	op_mem(jit, 0, wide, OP_LOAD, N_AX, SPARE2, 0);
	again = jit->at;
	mov(jit, true, N_R10, N_AX);
	op_regs(jit, wide, op, SPARE, N_R10);
	op_mem(jit, LOCK, wide, OP_CMPXCHG, N_R10, SPARE2, 0);
	jump(jit, CC_NE, again);
	mov(jit, wide, SPARE, N_AX);
	pop(jit, N_R10);
	pop(jit, N_AX);
	mov(jit, true, from, SPARE);
}

static bool atomic(struct jit *jit, const struct bpf_insn *insn)
{
	u8 size = BPF_SIZE(insn->code);
	bool wide = size == BPF_DW;
	u8 to = native_of[insn->dst_reg], from = native_of[insn->src_reg];

	/* Every load and store of this processor already has the order these two ask for. */
	if (insn->imm == BPF_LOAD_ACQ)
		return load(jit, size, false, to, from, insn->off);
	if (insn->imm == BPF_STORE_REL) {
		store(jit, size, from, to, insn->off);
		return true;
	}
	if (size != BPF_W && size != BPF_DW)
		return false;
	switch (insn->imm) {
	case BPF_ADD:
		op_mem(jit, LOCK, wide, OP_ADD, from, to, insn->off);
		return true;
	case BPF_AND:
		op_mem(jit, LOCK, wide, OP_AND, from, to, insn->off);
		return true;
	case BPF_OR:
		op_mem(jit, LOCK, wide, OP_OR, from, to, insn->off);
		return true;
	case BPF_XOR:
		op_mem(jit, LOCK, wide, OP_XOR, from, to, insn->off);
		return true;
	case BPF_ADD | BPF_FETCH:
		op_mem(jit, LOCK, wide, OP_XADD, from, to, insn->off);
		return true;
	case BPF_AND | BPF_FETCH:
		fetch(jit, wide, OP_AND, from, to, insn->off);
		return true;
	case BPF_OR | BPF_FETCH:
		fetch(jit, wide, OP_OR, from, to, insn->off);
		return true;
	case BPF_XOR | BPF_FETCH:
		fetch(jit, wide, OP_XOR, from, to, insn->off);
		return true;
	case BPF_XCHG:
		op_mem(jit, 0, wide, OP_XCHG, from, to, insn->off);
		return true;
	case BPF_CMPXCHG:
		/* What is compared is in BPF's register 0, as the processor has it too. */
		op_mem(jit, LOCK, wide, OP_CMPXCHG, from, to, insn->off);
		if (!wide)
			mov(jit, false, N_AX, N_AX);
		return true;
	}
	return false;
}

static bool one(struct jit *jit, const struct bpf_insn *insn, u32 index)
{
	u8 to = native_of[insn->dst_reg], from = native_of[insn->src_reg];
	u8 size = BPF_SIZE(insn->code);

	switch (BPF_CLASS(insn->code)) {
	case BPF_ALU:
	case BPF_ALU64:
		return arithmetic(jit, insn);
	case BPF_JMP:
	case BPF_JMP32:
		return go(jit, insn, index);
	case BPF_LD:
		if (insn->code != (BPF_LD | BPF_IMM | BPF_DW))
			return false;
		/* A function's address may change between the two times: the same length always. */
		mov_imm64(jit, to, (u64)(u32)insn[1].imm << 32 | (u32)insn[0].imm);
		return true;
	case BPF_LDX:
		switch (BPF_MODE(insn->code)) {
		case BPF_MEM:
			return load(jit, size, false, to, from, insn->off);
		case BPF_MEMSX:
			return load(jit, size, true, to, from, insn->off);
		case BPF_PROBE_MEM:
		case BPF_PROBE_MEMSX:
			load_maybe(jit, insn);
			return true;
		}
		return false;
	case BPF_ST:
		if (BPF_MODE(insn->code) == BPF_NOSPEC) {
			put(jit, 0xe8ae0f, 3);		/* lfence */
			return true;
		}
		if (BPF_MODE(insn->code) != BPF_MEM)
			return false;
		store_imm(jit, size, insn->imm, to, insn->off);
		return true;
	case BPF_STX:
		if (BPF_MODE(insn->code) == BPF_ATOMIC)
			return atomic(jit, insn);
		if (BPF_MODE(insn->code) != BPF_MEM)
			return false;
		store(jit, size, from, to, insn->off);
		return true;
	}
	return false;
}

bool hosted_jit_program(struct jit *jit)
{
	const struct bpf_prog *prog = jit->prog;
	u32 index;

	jit->at = 0;
	enter(jit);
	for (index = 0; index < prog->len; index++) {
		const struct bpf_insn *insn = &prog->insnsi[index];

		jit->start[index] = jit->at;
		if (!one(jit, insn, index)) {
			pr_info_once("bpf_jit: instruction %02x is left to the interpreter\n",
				     insn->code);
			return false;
		}
		/* The second half of a constant is no instruction. */
		if (insn->code == (BPF_LD | BPF_IMM | BPF_DW))
			jit->start[++index] = jit->at;
	}
	jit->start[prog->len] = jit->at;
	leave(jit);
	return true;
}
