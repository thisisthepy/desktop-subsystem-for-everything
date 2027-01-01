// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * SELinux and AppArmor at work in one kernel, for a guest of which one part has the policy of the one
 * and another part the profiles of the other.
 *
 * Linux starts at most one of the modules that say they are the only one of their kind
 * (LSM_FLAG_EXCLUSIVE), and both say so: the second one named in CONFIG_LSM or lsm= is left out. What
 * each of them keeps of a process, a file or a socket has a place of its own, and a call is allowed
 * only when both allow it. What is left of the reason are the places where the kernel gives the modules one
 * thing to share. For most of them the first module named has the answer, which is a matter of order. In
 * the two here the order does not help, because a module's 0 has the kernel ask the next one too:
 *
 * - A rule of the audit that names a label is read by one module, and its record is then handed to
 *   both, of which the other takes it for its own and follows a pointer that is none.
 * - The number of a label's name is asked of both, and one that does not know the name fails it.
 *
 * So the module that knew the name keeps the rule, and the first that knows a name gives its number.
 */

#include <linux/errno.h>
#include <linux/init.h>
#include <linux/lsm_hooks.h>
#include <linux/security.h>
#include <linux/slab.h>
#include <linux/string.h>

#include <asm/labels.h>

int __wrap_security_secctx_to_secid(const char *name, u32 length, u32 *number);

/* Each module that has the hook, in the order they were named. */
#define for_each_module(at, hook)						\
	for (at = static_calls_table.hook;					\
	     at < static_calls_table.hook + MAX_LSM_COUNT; at++)		\
		if (at->hl)

void __init hosted_labels_start(void)
{
	struct lsm_info *module;

	for (module = __start_lsm_info; module < __end_lsm_info; module++)
		if (!strcmp(module->name, "selinux") || !strcmp(module->name, "apparmor"))
			module->flags &= ~LSM_FLAG_EXCLUSIVE;
}

/* A module that answers 0 and gives no number does not know the name (the BPF module, for one). */
int __wrap_security_secctx_to_secid(const char *name, u32 length, u32 *number)
{
	struct lsm_static_call *at;
	int first = 0;

	for_each_module(at, secctx_to_secid) {
		int error;

		*number = 0;
		error = at->hl->hook.secctx_to_secid(name, length, number);
		if (!error && *number)
			return 0;
		if (!first)
			first = error;
	}
	*number = 0;
	return first;
}

#ifdef CONFIG_AUDIT
int __wrap_security_audit_rule_init(u32 field, u32 op, char *text, void **kept, gfp_t gfp);
int __wrap_security_audit_rule_match(struct lsm_prop *labels, u32 field, u32 op, void *kept);
void __wrap_security_audit_rule_free(void *kept);

/* A rule, with the module that made its record. */
struct owned_rule {
	u64 module;
	void *record;
};

/*
 * EINVAL has the audit keep the rule and ask again when a policy is loaded, so it goes before what
 * another module says of a name that is none of its own.
 */
int __wrap_security_audit_rule_init(u32 field, u32 op, char *text, void **kept, gfp_t gfp)
{
	struct owned_rule *rule;
	struct lsm_static_call *at;
	int answer = 0;

	*kept = NULL;
	rule = kzalloc(sizeof(*rule), gfp);
	if (!rule)
		return -ENOMEM;
	for_each_module(at, audit_rule_init) {
		int error;

		rule->record = NULL;
		error = at->hl->hook.audit_rule_init(field, op, text, &rule->record, gfp);
		if (!error && rule->record) {
			rule->module = at->hl->lsmid->id;
			*kept = rule;
			return 0;
		}
		if (error && answer != -EINVAL)
			answer = error;
	}
	kfree(rule);
	return answer;
}

int __wrap_security_audit_rule_match(struct lsm_prop *labels, u32 field, u32 op, void *kept)
{
	struct owned_rule *rule = kept;
	struct lsm_static_call *at;

	if (!rule)
		return 0;
	for_each_module(at, audit_rule_match)
		if (at->hl->lsmid->id == rule->module)
			return at->hl->hook.audit_rule_match(labels, field, op, rule->record);
	return 0;
}

void __wrap_security_audit_rule_free(void *kept)
{
	struct owned_rule *rule = kept;
	struct lsm_static_call *at;

	if (!rule)
		return;
	for_each_module(at, audit_rule_free)
		if (at->hl->lsmid->id == rule->module)
			at->hl->hook.audit_rule_free(rule->record);
	kfree(rule);
}
#endif
