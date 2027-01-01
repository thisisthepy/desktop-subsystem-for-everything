/*
 * Copyright 2026 The DSX Authors
 * SPDX-License-Identifier: Apache-2.0
 *
 * Windows of X11 as Vulkan's surfaces (dsl-x11-window-v1.xml).
 */
#pragma once

#include <vulkan/vulkan.h>

// The driver's own calls that make a surface of a window of X11, by their names; null for others.
PFN_vkVoidFunction x11WindowsProcAddr(const char* name);
