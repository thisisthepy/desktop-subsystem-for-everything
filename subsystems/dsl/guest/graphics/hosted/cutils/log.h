/*
 * Copyright 2026 The DSX Authors
 * SPDX-License-Identifier: Apache-2.0
 *
 * The log calls of the files that come from gfxstream's own guest code, by Mesa's log.
 */
#pragma once

#include "util/log.h"

#define ALOGE(...) mesa_loge(__VA_ARGS__)
#define ALOGW(...) mesa_logw(__VA_ARGS__)
#define ALOGI(...) mesa_logi(__VA_ARGS__)
#define ALOGD(...) mesa_logd(__VA_ARGS__)
#define ALOGV(...) mesa_logd(__VA_ARGS__)
