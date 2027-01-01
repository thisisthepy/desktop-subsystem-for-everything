// Copyright 2026 The DSX Authors
// SPDX-License-Identifier: Apache-2.0
//
// A guest decides which functions of Vulkan it calls, so one of them may be a function that the
// driver of the host's GPU does not have. Its place in the table of the driver's functions is
// empty then, and calling through it ended the renderer with every app it drew for
// (gfxstream patch 0064). This calls such functions, as the decoder does, with a driver that has
// only one.

#include <cstdio>
#include <cstring>
#include <string>
#include <vector>

#include "goldfish_vk_dispatch.h"

using namespace gfxstream::vk;

namespace {

int failures = 0;

void expect(bool holds, const char* what) {
    if (holds) return;
    std::fprintf(stderr, "failed: %s\n", what);
    ++failures;
}

int draws = 0;
VKAPI_ATTR void VKAPI_CALL draw(VkCommandBuffer, uint32_t, uint32_t, uint32_t, uint32_t) {
    ++draws;
}

VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL deviceFunction(VkDevice, const char* name) {
    return std::strcmp(name, "vkCmdDraw") == 0 ? reinterpret_cast<PFN_vkVoidFunction>(&draw)
                                               : nullptr;
}

VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL instanceFunction(VkInstance, const char* name) {
    return deviceFunction(VK_NULL_HANDLE, name);
}

std::vector<std::string> said;
void say(const char* name) { said.push_back(name); }

size_t emptyEntries(const VulkanDispatch& table) {
    using Entry = PFN_vkVoidFunction;
    static_assert(sizeof(table) % sizeof(Entry) == 0, "a table has only functions");
    size_t empty = 0;
    for (size_t at = 0; at < sizeof(table); at += sizeof(Entry)) {
        Entry entry;
        std::memcpy(&entry, reinterpret_cast<const char*>(&table) + at, sizeof(entry));
        empty += entry == nullptr;
    }
    return empty;
}

// The call that a guest's swapchain made, and one of each kind of answer.
void callsOfEmptyFunctionsFail(const VulkanDispatch& vk) {
    VkImageDrmFormatModifierPropertiesEXT properties = {
        VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_PROPERTIES_EXT, nullptr, 7};
    said.clear();
    for (int again = 0; again < 2; ++again) {
        expect(vk.vkGetImageDrmFormatModifierPropertiesEXT(VK_NULL_HANDLE, VK_NULL_HANDLE,
                                                           &properties) ==
                   VK_ERROR_EXTENSION_NOT_PRESENT,
               "a call that answers with a result answers with an error");
    }
    expect(properties.drmFormatModifier == 7, "what the guest gave is left as it was");
    expect(said == std::vector<std::string>{"vkGetImageDrmFormatModifierPropertiesEXT"},
           "the function is said once, by its name");

    vk.vkDestroyImage(VK_NULL_HANDLE, VK_NULL_HANDLE, nullptr);
    expect(vk.vkGetBufferDeviceAddress(VK_NULL_HANDLE, nullptr) == 0, "an address is none");
    expect(said.size() == 3, "each function is said");
}

void aDeviceWithOneFunction() {
    VulkanDispatch of{};
    of.vkGetDeviceProcAddr = &deviceFunction;
    VulkanDispatch vk;
    init_vulkan_dispatch_from_device(&of, VK_NULL_HANDLE, &vk);
    expect(vk.vkGetImageDrmFormatModifierPropertiesEXT == nullptr, "the driver has it not");
    refuse_missing_functions(&vk, &say);

    expect(emptyEntries(vk) == 0, "no function of a device's table is empty");
    callsOfEmptyFunctionsFail(vk);

    vk.vkCmdDraw(VK_NULL_HANDLE, 3, 1, 0, 0);
    expect(draws == 1, "what the driver has goes to the driver");
    expect(driver_has<&VulkanDispatch::vkCmdDraw>(&vk), "the driver has what it has");
    expect(!driver_has<&VulkanDispatch::vkGetBufferMemoryRequirements2>(&vk),
           "a function that refuses is not the driver's");
}

void anInstanceWithoutFunctions() {
    VulkanDispatch of{};
    of.vkGetInstanceProcAddr = &instanceFunction;
    VulkanDispatch vk;
    init_vulkan_dispatch_from_instance(&of, VK_NULL_HANDLE, &vk);
    refuse_missing_functions(&vk, &say);
    expect(emptyEntries(vk) == 0, "no function of an instance's table is empty");
    callsOfEmptyFunctionsFail(vk);
}

}  // namespace

int main() {
    aDeviceWithOneFunction();
    anInstanceWithoutFunctions();
    if (failures) return 1;
    std::puts("calls of functions the driver lacks: ok");
    return 0;
}
