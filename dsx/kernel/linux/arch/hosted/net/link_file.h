/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _HOSTED_NET_LINK_FILE_H
#define _HOSTED_NET_LINK_FILE_H

struct hosted_link_file;

/* HOSTED_LINK_LEND_FILE on the socket whose connection the host knows by `link` (link_file.c). */
long hosted_link_lend_file(unsigned long link, struct hosted_link_file __user *user);

#endif
