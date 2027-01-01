// Copyright 2026 The DSX Authors
// SPDX-License-Identifier: Apache-2.0
//
// Which Vulkan instances can ask what memory a device shares (gfxstream patch 0067). Dozen has the
// calls from Vulkan 1.1 and lists no extension for them; taken for a driver that shares no memory,
// it gave the images of a guest's app memory of their own, and the app's window stayed black.
//
// And what becomes of the windows' textures, which are shared the other way, where a driver takes
// them and then loses its device by the copy, as Dozen did.

#include <cstdio>

#include "dsx_device_match.h"
#include "dsx_window_import.h"

namespace {

int failures = 0;

void expect(bool holds, const char* what) {
    if (holds) return;
    std::fprintf(stderr, "failed: %s\n", what);
    ++failures;
}

}  // namespace

int main() {
    constexpr uint32_t v1_0 = 1u << 22;
    constexpr uint32_t v1_1 = v1_0 | (1u << 12);
    expect(dsx::instanceHasExternalMemory(v1_1, true, false), "Vulkan 1.1 has them, as Dozen's");
    expect(dsx::instanceHasExternalMemory(v1_0, true, true), "Vulkan 1.0 with the extension");
    expect(!dsx::instanceHasExternalMemory(v1_0, true, false), "Vulkan 1.0 without it");
    expect(!dsx::instanceHasExternalMemory(v1_1, false, true), "no call to ask with");

    expect(dsx::shares_window_textures(true, 3), "Dozen changes no layout of a shared image");
    expect(!dsx::shares_window_textures(true, 1), "one family has none to share with");
    expect(!dsx::shares_window_textures(false, 3), "a GPU's own driver");
    dsx::ImportFallback first;
    expect(first.failed() && first.reading_back(), "a first copy that fails is the last");
    expect(!first.failed(), "it is said once");
    dsx::ImportFallback later;
    later.copied();
    expect(!later.failed() && !later.reading_back(), "a GPU that was reset later goes on");
    dsx::ImportFallback told;
    told.read_back_only();
    expect(told.reading_back(), "one that is told to");
    if (failures == 0) std::puts("shared_memory_test: ok");
    return failures == 0 ? 0 : 1;
}
