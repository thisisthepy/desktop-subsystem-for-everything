// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// Bringing a task window's texture into the renderer's Vulkan device, and what happens when
// the driver refuses it. Each step of the import can fail; the line that says so names the
// step, the driver's result and the memory types involved, so a refusal on one GPU can be
// read from the window manager's log rather than guessed. A renderer whose driver refused a
// texture reads its frames back to memory instead, decided once, at the first refusal.

#ifndef DSX_WINDOW_IMPORT_H
#define DSX_WINDOW_IMPORT_H

#include <cstdint>
#include <cstdio>
#include <string>

namespace dsx {

// The step of importing a window's texture that failed.
enum class ImportStep {
    NoExtension,
    CreateImage,
    HandleProperties,
    NoMemoryType,
    AllocateMemory,
    BindMemory,
};

// The name of a VkResult, given as its integer value so this header needs no Vulkan header.
inline const char* vk_result_name(int32_t result) {
    switch (result) {
        case 0: return "VK_SUCCESS";
        case 1: return "VK_NOT_READY";
        case 2: return "VK_TIMEOUT";
        case 5: return "VK_INCOMPLETE";
        case -1: return "VK_ERROR_OUT_OF_HOST_MEMORY";
        case -2: return "VK_ERROR_OUT_OF_DEVICE_MEMORY";
        case -3: return "VK_ERROR_INITIALIZATION_FAILED";
        case -4: return "VK_ERROR_DEVICE_LOST";
        case -5: return "VK_ERROR_MEMORY_MAP_FAILED";
        case -6: return "VK_ERROR_LAYER_NOT_PRESENT";
        case -7: return "VK_ERROR_EXTENSION_NOT_PRESENT";
        case -8: return "VK_ERROR_FEATURE_NOT_PRESENT";
        case -9: return "VK_ERROR_INCOMPATIBLE_DRIVER";
        case -11: return "VK_ERROR_FORMAT_NOT_SUPPORTED";
        case -13: return "VK_ERROR_UNKNOWN";
        case -1000069000: return "VK_ERROR_OUT_OF_POOL_MEMORY";
        case -1000072003: return "VK_ERROR_INVALID_EXTERNAL_HANDLE";
        case -1000257000: return "VK_ERROR_INVALID_OPAQUE_CAPTURE_ADDRESS";
        default: return "an unnamed VkResult";
    }
}

inline const char* import_step_text(ImportStep step) {
    switch (step) {
        case ImportStep::NoExtension:
            return "the Vulkan driver has no vkGetMemoryWin32HandlePropertiesKHR "
                   "(VK_KHR_external_memory_win32)";
        case ImportStep::CreateImage:
            return "vkCreateImage for an external Direct3D 11 texture failed";
        case ImportStep::HandleProperties:
            return "vkGetMemoryWin32HandlePropertiesKHR refused the texture's handle";
        case ImportStep::NoMemoryType:
            return "no Vulkan memory type can hold the texture";
        case ImportStep::AllocateMemory:
            return "vkAllocateMemory could not import the texture";
        case ImportStep::BindMemory:
            return "vkBindImageMemory could not bind the imported texture";
    }
    return "an unknown step failed";
}

// The line that says why a `width` x `height` window texture could not be imported: the step,
// the driver's result (`result`, a VkResult), the memory types the image accepts
// (`image_bits`) and those the handle can be imported as (`handle_bits`).
inline std::string import_failure(ImportStep step, int32_t result, uint32_t width,
                                  uint32_t height, uint32_t image_bits, uint32_t handle_bits) {
    char line[512];
    std::snprintf(line, sizeof(line),
                  "could not import a %ux%u task window texture into Vulkan: %s (%s, %d); "
                  "image memory types 0x%x, handle memory types 0x%x",
                  width, height, import_step_text(step), vk_result_name(result), int(result),
                  image_bits, handle_bits);
    return line;
}

// Whether a window's texture is imported as an image that several queue families use at once.
//
// Direct3D 12 opens a texture of Direct3D 11 as one for simultaneous access, which has no layouts:
// commands that change its layout are refused as they are closed, and run all the same they cost the
// device. Dozen, which is Vulkan over Direct3D 12, records such changes for every image but one that
// is shared among queue families. A driver of the GPU's own has no such rule. There have to be two
// families to share it among.
inline bool shares_window_textures(bool dozen, uint32_t queue_families) {
    return dozen && queue_families >= 2;
}

// Whether the renderer's frames go to the window textures on the GPU or are read back to
// memory. The first refused import switches to reading back, once, for as long as the renderer
// runs: the same driver refuses the next texture too, and trying each frame would cost an
// import and a log line a frame.
class ImportFallback {
   public:
    // Frames are read back now.
    bool reading_back() const { return read_back_; }

    // An import was refused. Returns true only for the first refusal, when the switch is made
    // and said.
    bool refused() {
        if (read_back_) {
            return false;
        }
        read_back_ = true;
        return true;
    }

    // A frame was copied into a texture: the driver can do it.
    void copied() { copied_ = true; }

    // The device was lost, or refused the commands, while a frame was copied. Where none was ever
    // copied the driver is taken for one that cannot, as if it had refused the texture: the next
    // frame would lose the next device, and every app that draws with it. Returns true when the
    // switch is made and said.
    bool failed() { return !copied_ && refused(); }

    // Whoever started the renderer says to read every frame back.
    void read_back_only() { read_back_ = true; }

   private:
    bool read_back_ = false;
    bool copied_ = false;
};

}  // namespace dsx

#endif  // DSX_WINDOW_IMPORT_H
