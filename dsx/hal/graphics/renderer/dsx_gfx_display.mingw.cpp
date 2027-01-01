/*
 * Copyright 2026 The DSA Authors
 * SPDX-License-Identifier: Apache-2.0
 */

/* Per-display presentation on Windows: copies each display's newest color buffer into the
 * Direct3D 11 texture the embedder (the compositor) names for it, on the renderer's own Vulkan
 * queue.
 *
 * The color buffer stays at the largest size the task can have while its window is resized,
 * and the frame fills its top-left region, as large as the display's size (rcSetDisplayPose)
 * says. Only that region is copied, and the embedder is told its size.
 *
 * The guest sets a display's color buffer through the multi-display operations; this file
 * wraps that one operation so it also queues the frame for the presentation thread. The
 * thread keeps only the newest frame of each display, so a slow window never makes the
 * guest wait and never shows a stale frame after a newer one. */

#include "dsx_frame_damage.h"
#include "dsx_gfx_display_common.h"
#include "dsx_say_pictures.h"
#include "dsx_window_import.h"
#include "dsx_window_textures.h"

#include <set>

namespace {

using gfxstream::FrameBuffer;
using gfxstream::vk::BorrowedImageInfoVk;
using gfxstream::vk::VkEmulation;
using gfxstream::vk::VulkanDispatch;
using dsx::display::finish_copy;
using dsx::display::kNoDevice;
using dsx::display::read_frame;
using dsx::display::slow_copy_may_log;

/* A texture of the embedder's, imported into Vulkan. */
struct Target {
    uint32_t width = 0;
    uint32_t height = 0;
    VkImage image = VK_NULL_HANDLE;
    VkDeviceMemory memory = VK_NULL_HANDLE;
    /* Several queue families use the image, so none hands it over. */
    bool shared = false;
};

/* A frame waiting to be shown: its color buffer, and the display's size when it was set
 * (0 when the display has none). */
struct PendingFrame {
    uint32_t color_buffer = 0;
    uint32_t width = 0;
    uint32_t height = 0;
    /* Where it differs from the frame posted to the display before it. */
    dsx::FrameDamage damage;
    /* The display as the guest named it, with its word on secure layers (dsx_display_id.h),
     * which is what the embedder is given. Everything here goes by the task's display. */
    uint32_t shown_as = 0;
};

/* A ColorBuffer posted as a display's frame, and when it last was (steady clock). */
struct PostedBuffer {
    uint32_t width = 0;
    uint32_t height = 0;
    std::chrono::steady_clock::time_point last;
};

/* The ColorBuffers a display's frames came in lately, and what the log last said of them. */
struct DisplayBuffers {
    std::map<uint32_t, PostedBuffer> posted;
    std::string said;
};

/* How long a ColorBuffer counts as one of a display's frame buffers after its last frame. The
 * hwcomposer lets go of a second one after 2 s without use. */
constexpr auto kPostedBufferAge = std::chrono::seconds(5);

struct Presenter {
    std::mutex mutex;
    std::condition_variable wake;
    /* The newest frame set for each display, waiting to be shown. */
    std::map<uint32_t, PendingFrame> pending;
    /* Displays that lost their window: their imported textures go on the next pass. */
    std::vector<uint32_t> forget;
    /* Handles the embedder let go of, with their displays: their imports go before a handle is
     * looked up again, since the system may give its value to another texture. */
    std::vector<std::pair<uint32_t, void*>> let_go;
    /* The rows each display's frames start below the top of its textures, where there are any. */
    std::map<uint32_t, uint32_t> tops;
    bool stopping = false;
    std::thread thread;

    dsx_display_target_fn target_cb = nullptr;
    dsx_display_frame_fn frame_cb = nullptr;
    void* context = nullptr;
    /* Where frames go once the driver refused a window's texture: read back to memory and
     * handed over as pixels. Set after the presentation starts, so read under `mutex`. */
    dsx_display_pixels_fn pixels_cb = nullptr;
    void* pixels_context = nullptr;

    /* Only the presentation thread touches these. */
    /* Frames handed to the embedder so far, and the damage of each display's frames that never
     * reached it, which its next frame carries too. */
    uint64_t delivered = 0;
    std::map<uint32_t, dsx::FrameDamage> undelivered;
    /* Every texture of a window's that frames take turns between, imported once each. */
    dsx::WindowTextures<Target> targets;
    /* Whether frames are read back, decided at the first refused import. */
    dsx::ImportFallback fallback;
    /* The read-back frame, one buffer reused by every display, and the displays that had
     * one: freed when the last of them is forgotten. */
    std::vector<uint8_t> read_buffer;
    std::set<uint32_t> read_displays;
    std::map<uint32_t, DisplayBuffers> buffers;
    VkCommandPool pool = VK_NULL_HANDLE;
    VkCommandBuffer commands = VK_NULL_HANDLE;
    VkFence fence = VK_NULL_HANDLE;
    /* The renderer's device these objects were made on (VkEmulation::deviceGeneration). */
    uint64_t generation = 0;
};

std::mutex s_presenter_mutex;
Presenter* s_presenter = nullptr;
int (*s_original_set_display_color_buffer)(uint32_t, uint32_t) = nullptr;
int (*s_get_display_pose)(uint32_t, int32_t*, int32_t*, uint32_t*, uint32_t*) = nullptr;
bool s_hook_installed = false;

/* The frames of each ColorBuffer that wait for, or are in, their copy into a task window. A
 * composition into one of them waits until there are none (dsx_compose_guard.h), so the
 * hwcomposer can compose every frame of a task into one ColorBuffer. */
struct CopiesInFlight {
    std::mutex mutex;
    std::condition_variable done;
    std::map<uint32_t, uint32_t> frames;
};

CopiesInFlight& copies_in_flight() {
    /* Never destroyed: a render thread may still wait on it while the library unloads. */
    static CopiesInFlight* copies = new CopiesInFlight();
    return *copies;
}

void copy_queued(uint32_t color_buffer) {
    CopiesInFlight& copies = copies_in_flight();
    std::lock_guard<std::mutex> lock(copies.mutex);
    copies.frames[color_buffer]++;
}

void copy_finished(uint32_t color_buffer) {
    CopiesInFlight& copies = copies_in_flight();
    {
        std::lock_guard<std::mutex> lock(copies.mutex);
        auto it = copies.frames.find(color_buffer);
        if (it == copies.frames.end()) {
            return;
        }
        if (--it->second == 0) {
            copies.frames.erase(it);
        }
    }
    copies.done.notify_all();
}

/* dsx_compose_guard_fn: waits up to `timeout_ms` until no frame of `color_buffer` waits for or
 * is in its copy. Called on a guest's render thread, which holds no lock of the renderer's. */
int compose_guard(uint32_t color_buffer, uint32_t timeout_ms) {
    CopiesInFlight& copies = copies_in_flight();
    std::unique_lock<std::mutex> lock(copies.mutex);
    const bool free = copies.done.wait_for(lock, std::chrono::milliseconds(timeout_ms), [&] {
        return copies.frames.find(color_buffer) == copies.frames.end();
    });
    return free ? 1 : 0;
}

/* Set when the library loads, so every guest connection finds it: with no presentation
 * running nothing is copied, and no composition waits. */
struct ComposeGuardInstall {
    ComposeGuardInstall() { dsx_compose_target_guard = compose_guard; }
};
ComposeGuardInstall s_compose_guard_install;

/* Counts a frame's ColorBuffer as being copied until the copy has read it, or the frame was
 * dropped. */
class CopyHold {
   public:
    explicit CopyHold(uint32_t color_buffer) : color_buffer_(color_buffer) {}
    ~CopyHold() { release(); }
    CopyHold(const CopyHold&) = delete;
    CopyHold& operator=(const CopyHold&) = delete;

    void release() {
        if (color_buffer_ != 0) {
            copy_finished(color_buffer_);
            color_buffer_ = 0;
        }
    }

   private:
    uint32_t color_buffer_;
};

void log_once(const char* what) {
    static std::mutex log_mutex;
    static std::vector<std::string> said;
    std::lock_guard<std::mutex> lock(log_mutex);
    for (const auto& line : said) {
        if (line == what) {
            return;
        }
    }
    said.emplace_back(what);
    /* Through the renderer's log, which reaches the window manager's: the renderer's own
     * stderr goes nowhere. */
    WARN("%s", what);
}

VkEmulation* emulation() {
    FrameBuffer* fb = FrameBuffer::getFB();
    if (!fb || !fb->hasEmulationVk()) {
        return nullptr;
    }
    return &fb->getEmulationVk();
}

int hooked_set_display_color_buffer(uint32_t display_id, uint32_t color_buffer) {
    int result = s_original_set_display_color_buffer
                     ? s_original_set_display_color_buffer(display_id, color_buffer)
                     : 0;
    if (color_buffer == 0) {
        return result;
    }
    log_once("a guest display's first frame reached the renderer");
    /* Read here, on the thread that decodes the guest's commands, so the size is the one the
     * guest set just before this frame. */
    PendingFrame frame;
    frame.color_buffer = color_buffer;
    frame.shown_as = display_id;
    if (s_get_display_pose) {
        int32_t x = 0;
        int32_t y = 0;
        uint32_t w = 0;
        uint32_t h = 0;
        if (s_get_display_pose(display_id, &x, &y, &w, &h) == 0) {
            frame.width = w;
            frame.height = h;
        }
    }
    display_id = DSX_TASK_DISPLAY(display_id);
    if (FrameBuffer* fb = FrameBuffer::getFB()) {
        frame.damage.known = fb->dsaTakeComposeDamage(color_buffer, frame.damage.rect);
    }
    std::lock_guard<std::mutex> lock(s_presenter_mutex);
    if (!s_presenter) {
        log_once("a task window's frame was dropped: nothing copies frames into windows yet");
    }
    if (s_presenter) {
        std::lock_guard<std::mutex> pending_lock(s_presenter->mutex);
        auto replaced = s_presenter->pending.find(display_id);
        uint32_t dropped = 0;
        if (replaced != s_presenter->pending.end()) {
            /* The newer frame goes instead; the older is never copied. */
            dropped = replaced->second.color_buffer;
            frame.damage.unite(replaced->second.damage);
        }
        copy_queued(color_buffer);
        s_presenter->pending[display_id] = frame;
        if (dropped != 0) {
            copy_finished(dropped);
        }
        s_presenter->wake.notify_one();
    }
    return result;
}

/* Wraps the multi-display operation that sets a display's color buffer, once. */
bool install_hook() {
    if (s_hook_installed) {
        return true;
    }
    QAndroidMultiDisplayAgent operations = emugl::get_emugl_multi_display_operations();
    s_original_set_display_color_buffer = operations.setDisplayColorBuffer;
    s_get_display_pose = operations.getDisplayPose;
    operations.setDisplayColorBuffer = hooked_set_display_color_buffer;
    emugl::set_emugl_multi_display_operations(operations);
    s_hook_installed = true;
    return true;
}

void destroy_target(VkEmulation& emu, Target& target) {
    VulkanDispatch* vk = emu.getDeviceDispatch();
    if (target.image != VK_NULL_HANDLE) {
        vk->vkDestroyImage(emu.getDevice(), target.image, nullptr);
    }
    if (target.memory != VK_NULL_HANDLE) {
        vk->vkFreeMemory(emu.getDevice(), target.memory, nullptr);
    }
    target = Target{};
}

/* Imports the embedder's texture as a Vulkan image the copy can write. On failure returns
 * false and says why in `reason`: the step, the driver's result and the memory types. */
/* dsx::shares_window_textures, for the device the renderer draws on. */
bool shares_window_textures(VkEmulation& emu) {
    VulkanDispatch* ivk = emu.getInstanceDispatch();
    auto get_properties2 = ivk->vkGetPhysicalDeviceProperties2
                               ? ivk->vkGetPhysicalDeviceProperties2
                               : ivk->vkGetPhysicalDeviceProperties2KHR;
    if (!get_properties2) {
        return false;
    }
    VkPhysicalDeviceDriverProperties driver = {};
    driver.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES;
    VkPhysicalDeviceProperties2 properties = {};
    properties.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2;
    properties.pNext = &driver;
    get_properties2(emu.getPhysicalDevice(), &properties);
    uint32_t families = 0;
    ivk->vkGetPhysicalDeviceQueueFamilyProperties(emu.getPhysicalDevice(), &families, nullptr);
    return dsx::shares_window_textures(driver.driverID == VK_DRIVER_ID_MESA_DOZEN, families);
}

bool import_target(VkEmulation& emu, void* handle, uint32_t width, uint32_t height,
                   Target* out, std::string* reason) {
    VulkanDispatch* vk = emu.getDeviceDispatch();
    VkDevice device = emu.getDevice();
    if (!vk->vkGetMemoryWin32HandlePropertiesKHR) {
        *reason = dsx::import_failure(dsx::ImportStep::NoExtension, VK_SUCCESS, width, height,
                                      0, 0);
        return false;
    }
    const VkExternalMemoryHandleTypeFlagBits handle_type =
        VK_EXTERNAL_MEMORY_HANDLE_TYPE_D3D11_TEXTURE_BIT;

    VkExternalMemoryImageCreateInfo external_info = {};
    external_info.sType = VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO;
    external_info.handleTypes = handle_type;

    VkImageCreateInfo image_info = {};
    image_info.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO;
    image_info.pNext = &external_info;
    image_info.imageType = VK_IMAGE_TYPE_2D;
    image_info.format = VK_FORMAT_R8G8B8A8_UNORM;
    image_info.extent = {width, height, 1};
    image_info.mipLevels = 1;
    image_info.arrayLayers = 1;
    image_info.samples = VK_SAMPLE_COUNT_1_BIT;
    image_info.tiling = VK_IMAGE_TILING_OPTIMAL;
    image_info.usage = VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;
    image_info.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
    image_info.initialLayout = VK_IMAGE_LAYOUT_UNDEFINED;
    const uint32_t families[] = {0, 1};
    const bool shared = shares_window_textures(emu);
    if (shared) {
        image_info.sharingMode = VK_SHARING_MODE_CONCURRENT;
        image_info.queueFamilyIndexCount = 2;
        image_info.pQueueFamilyIndices = families;
    }

    Target target;
    target.shared = shared;
    target.width = width;
    target.height = height;
    VkResult result = vk->vkCreateImage(device, &image_info, nullptr, &target.image);
    if (result != VK_SUCCESS) {
        target.image = VK_NULL_HANDLE;
        *reason = dsx::import_failure(dsx::ImportStep::CreateImage, result, width, height, 0, 0);
        return false;
    }

    VkMemoryRequirements requirements = {};
    vk->vkGetImageMemoryRequirements(device, target.image, &requirements);
    VkMemoryWin32HandlePropertiesKHR handle_properties = {};
    handle_properties.sType = VK_STRUCTURE_TYPE_MEMORY_WIN32_HANDLE_PROPERTIES_KHR;
    result = vk->vkGetMemoryWin32HandlePropertiesKHR(device, handle_type, handle,
                                                     &handle_properties);
    if (result != VK_SUCCESS) {
        *reason = dsx::import_failure(dsx::ImportStep::HandleProperties, result, width, height,
                                      requirements.memoryTypeBits, 0);
        destroy_target(emu, target);
        return false;
    }
    uint32_t type_bits = requirements.memoryTypeBits & handle_properties.memoryTypeBits;
    if (type_bits == 0) {
        type_bits = handle_properties.memoryTypeBits;
    }
    if (type_bits == 0) {
        *reason = dsx::import_failure(dsx::ImportStep::NoMemoryType, VK_SUCCESS, width, height,
                                      requirements.memoryTypeBits,
                                      handle_properties.memoryTypeBits);
        destroy_target(emu, target);
        return false;
    }
    uint32_t type_index = 0;
    while (!(type_bits & (1u << type_index))) {
        type_index++;
    }

    VkMemoryDedicatedAllocateInfo dedicated = {};
    dedicated.sType = VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO;
    dedicated.image = target.image;

    VkImportMemoryWin32HandleInfoKHR import_info = {};
    import_info.sType = VK_STRUCTURE_TYPE_IMPORT_MEMORY_WIN32_HANDLE_INFO_KHR;
    import_info.pNext = &dedicated;
    import_info.handleType = handle_type;
    import_info.handle = static_cast<HANDLE>(handle);

    VkMemoryAllocateInfo allocate_info = {};
    allocate_info.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO;
    allocate_info.pNext = &import_info;
    allocate_info.allocationSize = requirements.size;
    allocate_info.memoryTypeIndex = type_index;
    result = vk->vkAllocateMemory(device, &allocate_info, nullptr, &target.memory);
    if (result != VK_SUCCESS) {
        target.memory = VK_NULL_HANDLE;
        *reason = dsx::import_failure(dsx::ImportStep::AllocateMemory, result, width, height,
                                      requirements.memoryTypeBits,
                                      handle_properties.memoryTypeBits);
        destroy_target(emu, target);
        return false;
    }
    result = vk->vkBindImageMemory(device, target.image, target.memory, 0);
    if (result != VK_SUCCESS) {
        *reason = dsx::import_failure(dsx::ImportStep::BindMemory, result, width, height,
                                      requirements.memoryTypeBits,
                                      handle_properties.memoryTypeBits);
        destroy_target(emu, target);
        return false;
    }
    *out = target;
    return true;
}

/* The renderer made a new device after a GPU reset: everything made on the old one went with
 * it, so it is forgotten, not destroyed, and made again on the new one as frames come. */
void follow_device(VkEmulation& emu, Presenter& presenter) {
    /* A device being made again may be gone already: nothing is destroyed on it, and the
     * objects are made again on the new one. */
    const uint64_t generation = emu.deviceUsable() ? emu.deviceGeneration() : kNoDevice;
    if (presenter.generation == generation) {
        return;
    }
    presenter.generation = generation;
    presenter.targets.device_lost();
    presenter.buffers.clear();
    presenter.pool = VK_NULL_HANDLE;
    presenter.commands = VK_NULL_HANDLE;
    presenter.fence = VK_NULL_HANDLE;
    log_once("the renderer made a new Vulkan device after a GPU reset; task windows follow it");
}

bool ensure_commands(VkEmulation& emu, Presenter& presenter) {
    if (presenter.commands != VK_NULL_HANDLE) {
        return true;
    }
    VulkanDispatch* vk = emu.getDeviceDispatch();
    VkDevice device = emu.getDevice();
    VkCommandPoolCreateInfo pool_info = {};
    pool_info.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO;
    pool_info.flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT;
    pool_info.queueFamilyIndex = emu.getQueueFamilyIndex();
    if (vk->vkCreateCommandPool(device, &pool_info, nullptr, &presenter.pool) != VK_SUCCESS) {
        return false;
    }
    VkCommandBufferAllocateInfo buffer_info = {};
    buffer_info.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO;
    buffer_info.commandPool = presenter.pool;
    buffer_info.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY;
    buffer_info.commandBufferCount = 1;
    if (vk->vkAllocateCommandBuffers(device, &buffer_info, &presenter.commands) != VK_SUCCESS) {
        return false;
    }
    VkFenceCreateInfo fence_info = {};
    fence_info.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO;
    if (vk->vkCreateFence(device, &fence_info, nullptr, &presenter.fence) != VK_SUCCESS) {
        return false;
    }
    return true;
}

VkImageMemoryBarrier image_barrier(VkImage image, VkAccessFlags src_access,
                                   VkAccessFlags dst_access, VkImageLayout old_layout,
                                   VkImageLayout new_layout, uint32_t src_family,
                                   uint32_t dst_family) {
    VkImageMemoryBarrier barrier = {};
    barrier.sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER;
    barrier.srcAccessMask = src_access;
    barrier.dstAccessMask = dst_access;
    barrier.oldLayout = old_layout;
    barrier.newLayout = new_layout;
    barrier.srcQueueFamilyIndex = src_family;
    barrier.dstQueueFamilyIndex = dst_family;
    barrier.image = image;
    barrier.subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
    return barrier;
}

void cmd_barriers(VulkanDispatch* vk, VkCommandBuffer commands, VkPipelineStageFlags src,
                  VkPipelineStageFlags dst, const std::vector<VkImageMemoryBarrier>& barriers) {
    if (barriers.empty()) {
        return;
    }
    vk->vkCmdPipelineBarrier(commands, src, dst, 0, 0, nullptr, 0, nullptr,
                             static_cast<uint32_t>(barriers.size()), barriers.data());
}

/* Says in the log, when it changed, which ColorBuffers `display_id`'s frames came in lately (the
 * hwcomposer's task frames, or an overlay's own buffers) and the window texture they are copied
 * into, so the memory each task window costs the renderer can be read beside the window
 * manager's own line for it. */
void report_buffers(Presenter& presenter, uint32_t display_id, uint32_t color_buffer,
                    uint32_t width, uint32_t height, const Target& target) {
    DisplayBuffers& buffers = presenter.buffers[display_id];
    const auto now = std::chrono::steady_clock::now();
    PostedBuffer& posted = buffers.posted[color_buffer];
    posted.width = width;
    posted.height = height;
    posted.last = now;
    for (auto it = buffers.posted.begin(); it != buffers.posted.end();) {
        if (now - it->second.last > kPostedBufferAge) {
            it = buffers.posted.erase(it);
        } else {
            ++it;
        }
    }
    uint64_t bytes = 0;
    std::string sizes;
    for (const auto& entry : buffers.posted) {
        const PostedBuffer& each = entry.second;
        bytes += uint64_t{each.width} * each.height * 4u;
        if (!sizes.empty()) {
            sizes += ", ";
        }
        sizes += std::to_string(each.width) + "x" + std::to_string(each.height);
    }
    const uint64_t texture_bytes = uint64_t{target.width} * target.height * 4u;
    char line[512];
    std::snprintf(line, sizeof(line),
                  "Display %u's frames came in %zu ColorBuffer(s) in the last %lld s (%s: %.1f "
                  "MiB), copied into the window manager's %ux%u window texture (%.1f MiB, "
                  "imported, not held twice).",
                  display_id, buffers.posted.size(),
                  static_cast<long long>(kPostedBufferAge.count()), sizes.c_str(),
                  static_cast<double>(bytes) / (1024.0 * 1024.0), target.width, target.height,
                  static_cast<double>(texture_bytes) / (1024.0 * 1024.0));
    /* Compared without the counts that change with every frame: only the buffers' number and
     * sizes and the texture's size. */
    const std::string key = std::to_string(buffers.posted.size()) + "|" + sizes + "|" +
                            std::to_string(target.width) + "x" + std::to_string(target.height);
    if (key != buffers.said) {
        buffers.said = key;
        WARN("%s", line);
    }
}

/* Destroys the imports of the handles the embedder let go of. */
void drop_let_go(VkEmulation& emu, Presenter& presenter) {
    std::vector<std::pair<uint32_t, void*>> let_go;
    {
        std::lock_guard<std::mutex> lock(presenter.mutex);
        let_go.swap(presenter.let_go);
    }
    for (const auto& [display_id, handle] : let_go) {
        presenter.targets.let_go(display_id, handle,
                                 [&](Target& target) { destroy_target(emu, target); });
    }
}

/* What became of a frame given to the GPU copy. */
enum class Copied {
    /* Copied and shown, or dropped. */
    Done,
    /* The driver refused the window's texture: the frame is to be read back instead. */
    ReadBack,
};

/* A frame could not be copied into a window's texture though the driver took the texture. */
Copied give_up_copying(Presenter& presenter) {
    if (presenter.fallback.failed()) {
        WARN("No frame was ever copied into a task window's texture on this GPU. Task windows show "
             "their frames read back to memory from now on.");
    }
    return presenter.fallback.reading_back() ? Copied::ReadBack : Copied::Done;
}

/* Copies the part of `frame`'s color buffer the frame fills into the display's texture and
 * tells the embedder. `hold` counts the color buffer as being copied, and is let go once the
 * copy has read it. */
Copied present(Presenter& presenter, uint32_t display_id, const PendingFrame& frame,
               CopyHold& hold) {
    const uint32_t color_buffer = frame.color_buffer;
    VkEmulation* emu = emulation();
    FrameBuffer* fb = FrameBuffer::getFB();
    if (!emu || !fb) {
        log_once("a task window's frame was dropped: the renderer has no Vulkan emulation or "
                 "frame buffer");
        return Copied::Done;
    }
    /* A lost device is made again on a thread of the renderer's own, which logs how long it
     * took; until then the frame is dropped at once, as the guest's calls fail at once. None
     * is made while the copy uses the device. */
    if (!emu->recoverIfLost()) {
        return Copied::Done;
    }
    auto device_use = emu->useDevice();
    follow_device(*emu, presenter);
    /* Held for the copy, so the guest destroying the buffer meanwhile cannot free its image. */
    auto keep_alive = fb->findColorBuffer(color_buffer);
    if (!keep_alive) {
        log_once("a task window's frame was dropped: its ColorBuffer is gone");
        return Copied::Done;
    }
    const uint32_t width = keep_alive->getWidth();
    const uint32_t height = keep_alive->getHeight();
    if (width == 0 || height == 0) {
        log_once("a task window's frame was dropped: its ColorBuffer has no size");
        return Copied::Done;
    }
    uint32_t above = 0;
    {
        std::lock_guard<std::mutex> lock(presenter.mutex);
        auto top = presenter.tops.find(display_id);
        above = top == presenter.tops.end() ? 0 : top->second;
    }
    const uint32_t texture_height = height + above;

    void* handle = presenter.target_cb(presenter.context, frame.shown_as, width, texture_height);
    const auto destroy = [&](Target& each) { destroy_target(*emu, each); };
    /* The answer may have let go of others: the last size's, once the window has a new one. */
    drop_let_go(*emu, presenter);
    if (!handle) {
        /* This frame goes nowhere. What the embedder still holds for the display stays imported:
         * an answer that came too late takes nothing away. */
        log_once("a task window's frame was dropped: no window gave a texture for its display");
        return Copied::Done;
    }
    Target* held = presenter.targets.find(display_id, handle);
    if (held && (held->width != width || held->height != texture_height)) {
        /* The embedder's textures keep their size, so this handle names another one now. */
        presenter.targets.let_go(display_id, handle, destroy);
        held = nullptr;
    }
    if (!held) {
        Target imported;
        std::string reason;
        if (!import_target(*emu, handle, width, texture_height, &imported, &reason)) {
            if (!presenter.fallback.refused()) {
                return Copied::ReadBack;
            }
            /* The driver will not take the windows' textures: no frame is copied into one
             * again, so the ones imported before go now. */
            presenter.targets.clear(destroy);
            WARN("%s. Task windows show their frames read back to memory from now on, "
                 "written into their textures by the CPU.",
                 reason.c_str());
            return Copied::ReadBack;
        }
        held = presenter.targets.keep(display_id, handle, imported);
        /* Once per texture: a resize that remakes the guest's buffers remakes it, so the log
         * shows each size a window's frames were copied at. */
        WARN("Display %u's frames go to a new %ux%u task window texture (frame %ux%u).",
             display_id, width, texture_height, frame.width, frame.height);
    }
    const Target& target = *held;
    if (!ensure_commands(*emu, presenter)) {
        log_once("could not set up the Vulkan commands that copy frames into task windows");
        return Copied::Done;
    }
    /* Borrowed last: borrowing records the layout the copy leaves the buffer in, so from
     * here on the copy must be submitted. */
    std::unique_ptr<BorrowedImageInfoVk> source = emu->borrowColorBufferForDisplay(color_buffer);
    if (!source) {
        return Copied::Done;
    }
    const uint32_t image_width = source->imageCreateInfo.extent.width;
    const uint32_t image_height = source->imageCreateInfo.extent.height;
    /* The region the frame fills: the display's size, clipped to the buffer, the texture and
     * the image. A display without a size fills the whole buffer. */
    uint32_t content_width = frame.width ? frame.width : width;
    uint32_t content_height = frame.height ? frame.height : height;
    content_width = std::min(std::min(content_width, width), image_width);
    content_height = std::min(std::min(content_height, height), image_height);
    if (content_width == 0 || content_height == 0) {
        return Copied::Done;
    }
    const int32_t copy_width = static_cast<int32_t>(content_width);

    if (image_width != width || image_height != height) {
        /* The buffer and its Vulkan image disagree on the size: the copy is cut to the smaller,
         * and the line says so, since a mismatch is one way a copy can reach past an image. */
        WARN("ColorBuffer %u of display %u is %ux%u, but its Vulkan image is %ux%u.",
             color_buffer, display_id, width, height, image_width, image_height);
    }

    VulkanDispatch* vk = emu->getDeviceDispatch();
    const uint32_t family = emu->getQueueFamilyIndex();

    std::vector<VkImageMemoryBarrier> acquire_transfers;
    std::vector<VkImageMemoryBarrier> acquire_layouts;
    std::vector<VkImageMemoryBarrier> release_layouts;
    std::vector<VkImageMemoryBarrier> release_transfers;
    gfxstream::vk::addNeededBarriersToUseBorrowedImage(
        *source, family, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
        VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, VK_ACCESS_TRANSFER_READ_BIT, &acquire_transfers,
        &acquire_layouts, &release_layouts, &release_transfers);

    /* The texture's earlier contents do not matter; it comes from and goes back to
     * Direct3D. */
    acquire_layouts.push_back(image_barrier(
        target.image, 0, VK_ACCESS_TRANSFER_WRITE_BIT, VK_IMAGE_LAYOUT_UNDEFINED,
        VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_QUEUE_FAMILY_IGNORED, VK_QUEUE_FAMILY_IGNORED));
    release_transfers.push_back(image_barrier(
        target.image, VK_ACCESS_TRANSFER_WRITE_BIT, 0, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        VK_IMAGE_LAYOUT_GENERAL, target.shared ? VK_QUEUE_FAMILY_IGNORED : family,
        target.shared ? VK_QUEUE_FAMILY_IGNORED : VK_QUEUE_FAMILY_EXTERNAL));

    /* The copy goes in bands of at most dsx::kMaxCopyPixels, each a submission of its own
     * that is waited for before the next: a frame of a window maximized on a 200% monitor
     * (2880x1800 and more) is never one GPU job, and the GPU can turn to other work between
     * the bands. The first band takes the images over, the last hands them back. */
    const std::vector<dsx::CopyBand> bands = dsx::copy_bands(content_width, content_height);
    uint64_t took_ns = 0;
    for (size_t band = 0; band < bands.size(); ++band) {
        const bool first = band == 0;
        const bool last = band + 1 == bands.size();
        const int32_t top = static_cast<int32_t>(bands[band].y);
        const int32_t bottom = top + static_cast<int32_t>(bands[band].rows);

        VkCommandBufferBeginInfo begin = {};
        begin.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO;
        begin.flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;
        vk->vkResetCommandBuffer(presenter.commands, 0);
        vk->vkBeginCommandBuffer(presenter.commands, &begin);
        if (first) {
            cmd_barriers(vk, presenter.commands, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT,
                         VK_PIPELINE_STAGE_TRANSFER_BIT, acquire_transfers);
            cmd_barriers(vk, presenter.commands, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT,
                         VK_PIPELINE_STAGE_TRANSFER_BIT, acquire_layouts);
        } else {
            /* After the bands before, and the layouts the first one set. */
            VkMemoryBarrier after = {};
            after.sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER;
            after.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT;
            after.dstAccessMask = VK_ACCESS_TRANSFER_READ_BIT | VK_ACCESS_TRANSFER_WRITE_BIT;
            vk->vkCmdPipelineBarrier(presenter.commands, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT,
                                     VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 1, &after, 0, nullptr, 0,
                                     nullptr);
        }

        if (first && above != 0) {
            const VkClearColorValue clear = {};
            const VkImageSubresourceRange whole = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
            vk->vkCmdClearColorImage(presenter.commands, target.image,
                                     VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, &clear, 1, &whole);
            VkMemoryBarrier cleared = {};
            cleared.sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER;
            cleared.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT;
            cleared.dstAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT;
            vk->vkCmdPipelineBarrier(presenter.commands, VK_PIPELINE_STAGE_TRANSFER_BIT,
                                     VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 1, &cleared, 0, nullptr,
                                     0, nullptr);
        }

        VkImageBlit region = {};
        region.srcSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1};
        region.srcOffsets[0] = {0, top, 0};
        region.srcOffsets[1] = {copy_width, bottom, 1};
        region.dstSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1};
        const int32_t below = static_cast<int32_t>(above);
        region.dstOffsets[0] = {0, top + below, 0};
        region.dstOffsets[1] = {copy_width, bottom + below, 1};
        vk->vkCmdBlitImage(presenter.commands, source->image,
                           VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, target.image,
                           VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &region, VK_FILTER_NEAREST);

        if (last) {
            cmd_barriers(vk, presenter.commands, VK_PIPELINE_STAGE_TRANSFER_BIT,
                         VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, release_layouts);
            cmd_barriers(vk, presenter.commands, VK_PIPELINE_STAGE_TRANSFER_BIT,
                         VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, release_transfers);
        }
        const VkResult recorded = vk->vkEndCommandBuffer(presenter.commands);
        if (recorded != VK_SUCCESS) {
            /* Such commands are not run: a driver over Direct3D 12 loses the device by them. */
            ERR("Vulkan refused the commands that copy a frame of display %u into its task window's "
                "%ux%u texture (%s, %d).",
                display_id, target.width, target.height, dsx::vk_result_name(recorded),
                int(recorded));
            return give_up_copying(presenter);
        }

        VkSubmitInfo submit = {};
        submit.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO;
        submit.commandBufferCount = 1;
        submit.pCommandBuffers = &presenter.commands;
        VkResult submitted;
        {
            android::base::AutoLock lock(*emu->getQueueLock());
            submitted = vk->vkQueueSubmit(emu->getQueue(), 1, &submit, presenter.fence);
        }
        if (submitted != VK_SUCCESS) {
            if (submitted == VK_ERROR_DEVICE_LOST) {
                /* The device is made again, and a frame after that finds the new one. */
                emu->noteDeviceLost();
                give_up_copying(presenter);
            }
            log_once("submitting the copy of a frame into a task window failed");
            return Copied::Done;
        }
        uint64_t band_ns = 0;
        const dsx::CopyEnd end = finish_copy(*emu, presenter.fence, &band_ns);
        took_ns += band_ns;
        switch (end) {
            case dsx::CopyEnd::Done:
                break;
            case dsx::CopyEnd::DeviceLost:
                ERR("The GPU was reset while a frame of display %u (ColorBuffer %u, %ux%u, frame "
                    "%ux%u) was copied into its task window's %ux%u texture (rows %d to %d, "
                    "band %zu of %zu).",
                    display_id, color_buffer, width, height, content_width, content_height,
                    target.width, target.height, top, bottom, band + 1, bands.size());
                /* The ColorBuffer went with the device: there is no frame to read back. */
                give_up_copying(presenter);
                return Copied::Done;
            case dsx::CopyEnd::Hung:
                /* The GPU may still run the command buffer: it and its fence are never used
                 * again, and the next frame makes new ones. */
                ERR("Copying a frame of display %u (ColorBuffer %u, %ux%u, frame %ux%u) into "
                    "its task window's %ux%u texture (rows %d to %d, band %zu of %zu) has not "
                    "finished in %llu ms; the GPU may have hung. The copy is given up and the "
                    "device is checked.",
                    display_id, color_buffer, width, height, content_width, content_height,
                    target.width, target.height, top, bottom, band + 1, bands.size(),
                    static_cast<unsigned long long>(band_ns / 1000000ull));
                presenter.pool = VK_NULL_HANDLE;
                presenter.commands = VK_NULL_HANDLE;
                presenter.fence = VK_NULL_HANDLE;
                return Copied::Done;
        }
    }
    if (took_ns > dsx::kCopySlowNs && slow_copy_may_log()) {
        WARN("Copying a frame of display %u (ColorBuffer %u, %ux%u, frame %ux%u) into its task "
             "window's %ux%u texture took %llu ms.",
             display_id, color_buffer, width, height, content_width, content_height,
             target.width, target.height, static_cast<unsigned long long>(took_ns / 1000000ull));
    }
    presenter.fallback.copied();
    /* The copy has read the color buffer: the guest may compose into it again while the
     * embedder shows the frame. */
    hold.release();
    report_buffers(presenter, display_id, color_buffer, width, height, target);
    presenter.delivered++;
    presenter.frame_cb(presenter.context, frame.shown_as, content_width, content_height + above);
    return Copied::Done;
}

/* Reads `frame` back to memory and hands it to the embedder's pixels callback, for a renderer
 * whose driver refused the windows' textures. Runs without the device lock: the read makes a
 * lost device again itself. */
void present_read_back(Presenter& presenter, uint32_t display_id, const PendingFrame& frame,
                       CopyHold& hold) {
    dsx_display_pixels_fn pixels = nullptr;
    void* context = nullptr;
    {
        std::lock_guard<std::mutex> lock(presenter.mutex);
        pixels = presenter.pixels_cb;
        context = presenter.pixels_context;
    }
    if (!pixels) {
        log_once("a task window's frame was dropped: the driver refused the window's texture "
                 "and nothing takes frames read back");
        return;
    }
    dsx::FrameSize shown;
    if (!read_frame(frame.color_buffer, frame.width, frame.height, presenter.read_buffer,
                    &shown)) {
        return;
    }
    /* The frame is in memory: the guest may compose into the color buffer again. */
    hold.release();
    presenter.read_displays.insert(display_id);
    presenter.delivered++;
    pixels(context, frame.shown_as, shown.width, shown.height, presenter.read_buffer.data());
}

/* For a test: says what the frame of `display_id` has before it leaves the renderer. */
void say_picture(uint32_t display_id, const PendingFrame& frame) {
    static std::map<uint32_t, uint64_t> numbers;
    const uint64_t number = ++numbers[display_id];
    if (!dsx::says_frame(number)) {
        return;
    }
    std::vector<uint8_t> pixels;
    dsx::FrameSize shown;
    if (!read_frame(frame.color_buffer, frame.width, frame.height, pixels, &shown)) {
        WARN("Frame %llu of display %u, ColorBuffer %u, could not be read.",
             static_cast<unsigned long long>(number), display_id, frame.color_buffer);
        return;
    }
    WARN("Frame %llu of display %u, ColorBuffer %u, has %s (%ux%u).",
         static_cast<unsigned long long>(number), display_id, frame.color_buffer,
         dsx::points_of(pixels.data(), shown.width, shown.height).c_str(), shown.width,
         shown.height);
}

void run(Presenter* presenter) {
    for (;;) {
        std::map<uint32_t, PendingFrame> frames;
        std::vector<uint32_t> forget;
        bool let_go = false;
        {
            std::unique_lock<std::mutex> lock(presenter->mutex);
            presenter->wake.wait(lock, [presenter] {
                return presenter->stopping || !presenter->pending.empty() ||
                       !presenter->forget.empty() || !presenter->let_go.empty();
            });
            if (presenter->stopping) {
                break;
            }
            frames.swap(presenter->pending);
            forget.swap(presenter->forget);
            let_go = !presenter->let_go.empty();
        }
        if (let_go) {
            if (VkEmulation* emu = emulation()) {
                auto device_use = emu->useDevice();
                follow_device(*emu, *presenter);
                drop_let_go(*emu, *presenter);
            } else {
                /* No device: nothing was imported. */
                std::lock_guard<std::mutex> lock(presenter->mutex);
                presenter->let_go.clear();
            }
        }
        if (!forget.empty()) {
            if (VkEmulation* emu = emulation()) {
                auto device_use = emu->useDevice();
                follow_device(*emu, *presenter);
                for (uint32_t display_id : forget) {
                    presenter->targets.forget(
                        display_id, [&](Target& target) { destroy_target(*emu, target); });
                    presenter->buffers.erase(display_id);
                    presenter->undelivered.erase(display_id);
                }
            }
            for (uint32_t display_id : forget) {
                presenter->read_displays.erase(display_id);
            }
            if (presenter->read_displays.empty() && !presenter->read_buffer.empty()) {
                /* No window shows read-back frames: their buffer goes. */
                std::vector<uint8_t>().swap(presenter->read_buffer);
            }
            /* What the window's display held may now be the trim's to give back. */
            dsx_gfx_trim_work();
        }
        for (const auto& [display_id, frame] : frames) {
            CopyHold hold(frame.color_buffer);
            dsx::FrameDamage damage = frame.damage;
            auto missed = presenter->undelivered.find(display_id);
            if (missed != presenter->undelivered.end()) {
                damage.unite(missed->second);
                presenter->undelivered.erase(missed);
            }
            if (dsx::says_pictures()) {
                say_picture(display_id, frame);
            }
            const uint64_t before = presenter->delivered;
            {
                dsx::FrameDamageScope scope(damage);
            if (presenter->fallback.reading_back() ||
                present(*presenter, display_id, frame, hold) == Copied::ReadBack) {
                present_read_back(*presenter, display_id, frame, hold);
            }
            }
            if (presenter->delivered == before) {
                presenter->undelivered[display_id] = damage;
            }
        }
    }
    VkEmulation* emu = emulation();
    if (!emu) {
        return;
    }
    auto device_use = emu->useDevice();
    follow_device(*emu, *presenter);
    presenter->targets.clear([&](Target& target) { destroy_target(*emu, target); });
    VulkanDispatch* vk = emu->getDeviceDispatch();
    if (presenter->fence != VK_NULL_HANDLE) {
        vk->vkDestroyFence(emu->getDevice(), presenter->fence, nullptr);
    }
    if (presenter->pool != VK_NULL_HANDLE) {
        vk->vkDestroyCommandPool(emu->getDevice(), presenter->pool, nullptr);
    }
}

void start_presenter(Presenter* presenter) {
    presenter->thread = std::thread(run, presenter);
    std::lock_guard<std::mutex> lock(s_presenter_mutex);
    s_presenter = presenter;
}

void stop_presenter() {
    Presenter* presenter = nullptr;
    {
        std::lock_guard<std::mutex> lock(s_presenter_mutex);
        presenter = s_presenter;
        s_presenter = nullptr;
    }
    if (!presenter) {
        return;
    }
    {
        std::lock_guard<std::mutex> lock(presenter->mutex);
        presenter->stopping = true;
        presenter->wake.notify_one();
    }
    if (presenter->thread.joinable()) {
        presenter->thread.join();
    }
    /* Frames never taken for a copy: a composition waits for none of them. */
    for (const auto& entry : presenter->pending) {
        copy_finished(entry.second.color_buffer);
    }
    presenter->pending.clear();
    delete presenter;
}

}  // namespace

extern "C" DSX_GFX_EXPORT int dsx_gfx_set_display_callbacks2(dsx_display_target_fn target,
                                                             dsx_display_frame_fn frame,
                                                             void* context) {
    stop_presenter();
    if (!target || !frame) {
        return 0;
    }
    if (!emulation() || !install_hook()) {
        return -1;
    }
    auto* presenter = new Presenter();
    presenter->target_cb = target;
    presenter->frame_cb = frame;
    presenter->context = context;
    start_presenter(presenter);
    return 0;
}

extern "C" DSX_GFX_EXPORT void dsx_gfx_forget_display(uint32_t display_id) {
    display_id = DSX_TASK_DISPLAY(display_id);
    std::lock_guard<std::mutex> lock(s_presenter_mutex);
    Presenter* presenter = s_presenter;
    if (!presenter) {
        return;
    }
    std::lock_guard<std::mutex> frames(presenter->mutex);
    auto pending = presenter->pending.find(display_id);
    if (pending != presenter->pending.end()) {
        copy_finished(pending->second.color_buffer);
        presenter->pending.erase(pending);
    }
    presenter->tops.erase(display_id);
    presenter->forget.push_back(display_id);
    presenter->wake.notify_one();
}

extern "C" DSX_GFX_EXPORT int dsx_gfx_set_display_top(uint32_t display_id, uint32_t rows) {
    display_id = DSX_TASK_DISPLAY(display_id);
    std::lock_guard<std::mutex> lock(s_presenter_mutex);
    Presenter* presenter = s_presenter;
    if (!presenter) {
        return -1;
    }
    std::lock_guard<std::mutex> frames(presenter->mutex);
    if (rows == 0) {
        presenter->tops.erase(display_id);
    } else {
        presenter->tops[display_id] = rows;
    }
    return 0;
}

extern "C" DSX_GFX_EXPORT void dsx_gfx_let_go_texture(uint32_t display_id, void* texture) {
    display_id = DSX_TASK_DISPLAY(display_id);
    std::lock_guard<std::mutex> lock(s_presenter_mutex);
    Presenter* presenter = s_presenter;
    if (!presenter || !texture) {
        return;
    }
    std::lock_guard<std::mutex> frames(presenter->mutex);
    presenter->let_go.emplace_back(display_id, texture);
    presenter->wake.notify_one();
}

extern "C" DSX_GFX_EXPORT int dsx_gfx_get_adapter_luid(uint8_t luid[8]) {
    VkEmulation* emu = emulation();
    if (!emu || !luid) {
        return -1;
    }
    VulkanDispatch* ivk = emu->getInstanceDispatch();
    auto get_properties2 = ivk->vkGetPhysicalDeviceProperties2
                               ? ivk->vkGetPhysicalDeviceProperties2
                               : ivk->vkGetPhysicalDeviceProperties2KHR;
    if (!get_properties2) {
        return -1;
    }
    VkPhysicalDeviceIDProperties id_properties = {};
    id_properties.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES;
    VkPhysicalDeviceProperties2 properties = {};
    properties.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2;
    properties.pNext = &id_properties;
    get_properties2(emu->getPhysicalDevice(), &properties);
    if (!id_properties.deviceLUIDValid) {
        return -1;
    }
    std::memcpy(luid, id_properties.deviceLUID, 8);
    return 0;
}

/* On Windows frames go to the window textures on the GPU (dsx_gfx_set_display_callbacks2);
 * this registers where they go instead when the driver refuses those textures, for the
 * presentation running now. With none running it starts one that reads every frame back, as on
 * the other hosts. */
extern "C" DSX_GFX_EXPORT int dsx_gfx_set_display_pixels_callback(dsx_display_pixels_fn pixels,
                                                                  void* context) {
    std::unique_lock<std::mutex> lock(s_presenter_mutex);
    Presenter* presenter = s_presenter;
    if (!presenter) {
        lock.unlock();
        if (!pixels) {
            return 0;
        }
        if (!emulation() || !install_hook()) {
            return -1;
        }
        presenter = new Presenter();
        presenter->pixels_cb = pixels;
        presenter->pixels_context = context;
        presenter->fallback.read_back_only();
        start_presenter(presenter);
        return 0;
    }
    std::lock_guard<std::mutex> frames(presenter->mutex);
    presenter->pixels_cb = pixels;
    presenter->pixels_context = pixels ? context : nullptr;
    return 0;
}

extern "C" DSX_GFX_EXPORT int dsx_gfx_set_display_dmabuf_callbacks(dsx_display_dmabuf_fn,
                                                                   dsx_display_dmabuf_frame_fn,
                                                                   dsx_display_pixels_fn, void*) {
    return -1;
}

extern "C" DSX_GFX_EXPORT int dsx_gfx_set_display_iosurface_callbacks(
    dsx_display_iosurface_fn, dsx_display_iosurface_frame_fn, dsx_display_pixels_fn, void*) {
    return -1;
}

void dsx_gfx_display_shutdown(void) { stop_presenter(); }
