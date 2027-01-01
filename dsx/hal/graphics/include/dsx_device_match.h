// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// Which of a guest instance's physical devices is the one the renderer runs on.
//
// gfxstream shows a guest only the device the renderer chose, found by its device UUID. When
// the renderer's instance did not ask for ID properties, it has no UUID, and gfxstream read the
// empty value anyway: no device matched, the guest saw none, and ANGLE failed every display
// with VK_ERROR_INITIALIZATION_FAILED (-3). That happened under Dozen on a Snapdragon X, whose
// instance lists none of the external capabilities extensions the check looked for, though a
// Vulkan 1.1 instance has ID properties in its core.
//
// So the UUID decides where both sides have one, and otherwise the device's vendor, device ID
// and name, which a guest instance in the same process reads from the same driver.

#pragma once

#include <cstdint>
#include <cstring>

namespace dsx {

inline constexpr uint32_t kDeviceUuidSize = 16;
inline constexpr uint32_t kDeviceNameSize = 256;

struct DeviceIdentity {
    uint32_t vendorId = 0;
    uint32_t deviceId = 0;
    const char* name = "";
    // Null where the instance could not ask for it.
    const uint8_t* uuid = nullptr;
};

inline bool isRendererDevice(const DeviceIdentity& renderer, const DeviceIdentity& candidate) {
    if (renderer.uuid && candidate.uuid) {
        return std::memcmp(renderer.uuid, candidate.uuid, kDeviceUuidSize) == 0;
    }
    return renderer.vendorId == candidate.vendorId && renderer.deviceId == candidate.deviceId &&
           std::strncmp(renderer.name, candidate.name, kDeviceNameSize) == 0;
}

// Whether an instance of `apiVersion` (VK_MAKE_VERSION) with these extensions can ask a device
// for its ID properties: Vulkan 1.1 has them in its core.
inline bool instanceHasIdProperties(uint32_t apiVersion, bool externalCapabilitiesExtension) {
    return externalCapabilitiesExtension || apiVersion >= ((1u << 22) | (1u << 12));
}

// Whether an instance of `apiVersion` can ask what memory a device shares with others:
// VK_KHR_external_memory_capabilities adds the calls, on top of
// VK_KHR_get_physical_device_properties2, and Vulkan 1.1 has them in its core. Dozen is a driver
// of the second kind. Taken for one that shares no memory, it gave each image of a guest's app
// memory of its own, and every window it drew stayed black.
inline bool instanceHasExternalMemory(uint32_t apiVersion, bool properties2,
                                      bool externalMemoryCapabilities) {
    return properties2 &&
           (externalMemoryCapabilities || apiVersion >= ((1u << 22) | (1u << 12)));
}

}  // namespace dsx
