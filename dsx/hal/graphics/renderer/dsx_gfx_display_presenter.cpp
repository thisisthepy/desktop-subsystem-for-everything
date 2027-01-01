/*
 * Copyright 2026 The DSA Authors
 * SPDX-License-Identifier: Apache-2.0
 */

/* Per-display presentation on the hosts without Direct3D, Linux and macOS: there is no
 * Direct3D texture to copy into. Each display's newest frame is copied on the GPU into a ring
 * of linear Vulkan images the renderer exports as dmabufs, which the embedder hands to the
 * Wayland compositor (linux-dmabuf): nothing goes through the CPU. Where the driver cannot
 * export a dmabuf, or the embedder asks for it, the frame is read back to memory instead and
 * handed over as pixels. A host with a way of its own goes first: macOS copies into the
 * embedder's IOSurface (dsx_gfx_display.macos.cpp). The hook and the pending frames work as on
 * Windows: only the newest frame of each display is kept, so a slow window never makes the
 * guest wait. */

#include "dsx_gfx_display_presenter.h"

namespace dsx::display {

namespace {

/* DRM_FORMAT_ABGR8888: R, G, B, A in memory, as VK_FORMAT_R8G8B8A8_UNORM. */
constexpr uint32_t kFourccAbgr8888 = 0x34324241;
constexpr uint64_t kModifierLinear = 0;

std::mutex s_presenter_mutex;
PixelPresenter* s_presenter = nullptr;
int (*s_original_set_display_color_buffer)(uint32_t, uint32_t) = nullptr;
int (*s_get_display_pose)(uint32_t, int32_t*, int32_t*, uint32_t*, uint32_t*) = nullptr;
bool s_hook_installed = false;

}  // namespace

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

namespace {

int hooked_set_display_color_buffer(uint32_t display_id, uint32_t color_buffer) {
    int result = s_original_set_display_color_buffer
                     ? s_original_set_display_color_buffer(display_id, color_buffer)
                     : 0;
    if (color_buffer == 0) {
        return result;
    }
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
    if (s_presenter) {
        std::lock_guard<std::mutex> pending_lock(s_presenter->mutex);
        auto replaced = s_presenter->pending.find(display_id);
        if (replaced != s_presenter->pending.end()) {
            frame.damage.unite(replaced->second.damage);
        }
        s_presenter->pending[display_id] = frame;
        s_presenter->wake.notify_one();
    }
    return result;
}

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

void destroy_slot(VkEmulation& emu, Slot& slot) {
    VulkanDispatch* vk = emu.getDeviceDispatch();
    if (slot.image != VK_NULL_HANDLE) {
        vk->vkDestroyImage(emu.getDevice(), slot.image, nullptr);
    }
    if (slot.memory != VK_NULL_HANDLE) {
        vk->vkFreeMemory(emu.getDevice(), slot.memory, nullptr);
    }
    slot = Slot{};
}

/* Makes a linear image the copy can write and the compositor can read, and exports its
 * memory as a dmabuf to the embedder, for the frames shown as `display_id`. */
bool export_slot(VkEmulation& emu, PixelPresenter& presenter, uint32_t display_id,
                 uint32_t index, uint32_t width, uint32_t height, Slot* out) {
    VulkanDispatch* vk = emu.getDeviceDispatch();
    VkDevice device = emu.getDevice();
    if (!emu.supportsDmaBuf()) {
        log_once("the Vulkan device cannot export dmabufs (VK_EXT_external_memory_dma_buf); "
                 "frames are read back instead");
        return false;
    }
    if (!vk->vkGetMemoryFdKHR) {
        log_once("the Vulkan driver cannot export memory (VK_KHR_external_memory_fd); "
                 "frames are read back instead");
        return false;
    }
    VkExternalMemoryImageCreateInfo external_info = {};
    external_info.sType = VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO;
    external_info.handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT;

    VkImageCreateInfo image_info = {};
    image_info.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO;
    image_info.pNext = &external_info;
    image_info.imageType = VK_IMAGE_TYPE_2D;
    image_info.format = VK_FORMAT_R8G8B8A8_UNORM;
    image_info.extent = {width, height, 1};
    image_info.mipLevels = 1;
    image_info.arrayLayers = 1;
    image_info.samples = VK_SAMPLE_COUNT_1_BIT;
    image_info.tiling = VK_IMAGE_TILING_LINEAR;
    image_info.usage = VK_IMAGE_USAGE_TRANSFER_DST_BIT;
    image_info.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
    image_info.initialLayout = VK_IMAGE_LAYOUT_UNDEFINED;

    Slot slot;
    slot.width = width;
    slot.height = height;
    if (vk->vkCreateImage(device, &image_info, nullptr, &slot.image) != VK_SUCCESS) {
        log_once("the Vulkan driver cannot make an exportable image; frames are read back");
        return false;
    }
    VkMemoryRequirements requirements = {};
    vk->vkGetImageMemoryRequirements(device, slot.image, &requirements);
    uint32_t type_index = UINT32_MAX;
    VkPhysicalDeviceMemoryProperties memory = {};
    emu.getInstanceDispatch()->vkGetPhysicalDeviceMemoryProperties(emu.getPhysicalDevice(),
                                                                   &memory);
    for (uint32_t i = 0; i < memory.memoryTypeCount; i++) {
        if ((requirements.memoryTypeBits & (1u << i)) &&
            (memory.memoryTypes[i].propertyFlags & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)) {
            type_index = i;
            break;
        }
    }
    if (type_index == UINT32_MAX) {
        for (uint32_t i = 0; i < memory.memoryTypeCount; i++) {
            if (requirements.memoryTypeBits & (1u << i)) {
                type_index = i;
                break;
            }
        }
    }
    if (type_index == UINT32_MAX) {
        destroy_slot(emu, slot);
        return false;
    }
    VkMemoryDedicatedAllocateInfo dedicated = {};
    dedicated.sType = VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO;
    dedicated.image = slot.image;
    VkExportMemoryAllocateInfo export_info = {};
    export_info.sType = VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO;
    export_info.pNext = &dedicated;
    export_info.handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT;
    VkMemoryAllocateInfo allocate_info = {};
    allocate_info.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO;
    allocate_info.pNext = &export_info;
    allocate_info.allocationSize = requirements.size;
    allocate_info.memoryTypeIndex = type_index;
    if (vk->vkAllocateMemory(device, &allocate_info, nullptr, &slot.memory) != VK_SUCCESS ||
        vk->vkBindImageMemory(device, slot.image, slot.memory, 0) != VK_SUCCESS) {
        log_once("the Vulkan driver cannot export an image as a dmabuf; frames are read back");
        destroy_slot(emu, slot);
        return false;
    }
    VkMemoryGetFdInfoKHR fd_info = {};
    fd_info.sType = VK_STRUCTURE_TYPE_MEMORY_GET_FD_INFO_KHR;
    fd_info.memory = slot.memory;
    fd_info.handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT;
    int fd = -1;
    if (vk->vkGetMemoryFdKHR(device, &fd_info, &fd) != VK_SUCCESS || fd < 0) {
        log_once("the Vulkan driver did not export a dmabuf; frames are read back");
        destroy_slot(emu, slot);
        return false;
    }
    VkImageSubresource subresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0};
    VkSubresourceLayout layout = {};
    vk->vkGetImageSubresourceLayout(device, slot.image, &subresource, &layout);
    /* The embedder owns the descriptor from here, whatever it answers. */
    if (presenter.dmabuf_cb(presenter.context, display_id, index, width, height, fd,
                            static_cast<uint32_t>(layout.rowPitch),
                            static_cast<uint32_t>(layout.offset), kFourccAbgr8888,
                            kModifierLinear) != 0) {
        destroy_slot(emu, slot);
        return false;
    }
    *out = slot;
    return true;
}

}  // namespace

bool ensure_commands(VkEmulation& emu, PixelPresenter& presenter) {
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
    return vk->vkCreateFence(device, &fence_info, nullptr, &presenter.fence) == VK_SUCCESS;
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

namespace {

void cmd_barriers(VulkanDispatch* vk, VkCommandBuffer commands, VkPipelineStageFlags src,
                  VkPipelineStageFlags dst, const std::vector<VkImageMemoryBarrier>& barriers) {
    if (barriers.empty()) {
        return;
    }
    vk->vkCmdPipelineBarrier(commands, src, dst, 0, 0, nullptr, 0, nullptr,
                             static_cast<uint32_t>(barriers.size()), barriers.data());
}

}  // namespace

/* Copies the top-left `width` x `height` of `source` into `target` on the GPU. The copy goes in
 * bands of at most dsx::kMaxCopyPixels, each a submission of its own that is waited for before
 * the next, as on Windows: a frame of a window maximized on a HiDPI monitor (2880x1800 and more)
 * is never one GPU job, and the GPU can turn to other work between the bands. A blit (`blit`)
 * converts between formats, as from the ColorBuffer's RGBA into a BGRA IOSurface; otherwise the
 * pixels are copied as they are. True when the whole frame was copied; false when the copy was
 * given up (the device was lost or hung, or the submission failed), and the frame is dropped. */
bool copy_in_bands(VkEmulation& emu, PixelPresenter& presenter, uint32_t display_id,
                   VkImage source, VkImage target, uint32_t width, uint32_t height, bool blit,
                   const CopyBarriers& barriers) {
    VulkanDispatch* vk = emu.getDeviceDispatch();
    const std::vector<dsx::CopyBand> bands = dsx::copy_bands(width, height);
    uint64_t took_ns = 0;
    for (size_t band = 0; band < bands.size(); ++band) {
        const bool first = band == 0;
        const bool last = band + 1 == bands.size();
        const int32_t top = static_cast<int32_t>(bands[band].y);
        const uint32_t rows = bands[band].rows;

        VkCommandBufferBeginInfo begin = {};
        begin.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO;
        begin.flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;
        vk->vkResetCommandBuffer(presenter.commands, 0);
        vk->vkBeginCommandBuffer(presenter.commands, &begin);
        if (first) {
            cmd_barriers(vk, presenter.commands, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT,
                         VK_PIPELINE_STAGE_TRANSFER_BIT, barriers.acquire_transfers);
            cmd_barriers(vk, presenter.commands, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT,
                         VK_PIPELINE_STAGE_TRANSFER_BIT, barriers.acquire_layouts);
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
        if (blit) {
            /* The sizes match, so nothing is scaled. */
            VkImageBlit region = {};
            region.srcSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1};
            region.srcOffsets[0] = {0, top, 0};
            region.srcOffsets[1] = {static_cast<int32_t>(width),
                                    top + static_cast<int32_t>(rows), 1};
            region.dstSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1};
            region.dstOffsets[0] = region.srcOffsets[0];
            region.dstOffsets[1] = region.srcOffsets[1];
            vk->vkCmdBlitImage(presenter.commands, source, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                               target, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &region,
                               VK_FILTER_NEAREST);
        } else {
            VkImageCopy region = {};
            region.srcSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1};
            region.srcOffset = {0, top, 0};
            region.dstSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1};
            region.dstOffset = {0, top, 0};
            region.extent = {width, rows, 1};
            vk->vkCmdCopyImage(presenter.commands, source, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                               target, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &region);
        }
        if (last) {
            cmd_barriers(vk, presenter.commands, VK_PIPELINE_STAGE_TRANSFER_BIT,
                         VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, barriers.release_layouts);
            cmd_barriers(vk, presenter.commands, VK_PIPELINE_STAGE_TRANSFER_BIT,
                         VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, barriers.release_transfers);
        }
        vk->vkEndCommandBuffer(presenter.commands);

        VkSubmitInfo submit = {};
        submit.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO;
        submit.commandBufferCount = 1;
        submit.pCommandBuffers = &presenter.commands;
        VkResult submitted;
        {
            android::base::AutoLock lock(*emu.getQueueLock());
            submitted = vk->vkQueueSubmit(emu.getQueue(), 1, &submit, presenter.fence);
        }
        if (submitted != VK_SUCCESS) {
            if (submitted == VK_ERROR_DEVICE_LOST) {
                /* The device is made again, and a frame after that finds the new one. */
                emu.noteDeviceLost();
            }
            log_once("submitting the copy of a frame into a task window failed");
            return false;
        }
        uint64_t band_ns = 0;
        const dsx::CopyEnd end = finish_copy(emu, presenter.fence, &band_ns);
        took_ns += band_ns;
        switch (end) {
            case dsx::CopyEnd::Done:
                break;
            case dsx::CopyEnd::DeviceLost:
                ERR("The GPU was reset while a frame of display %u (%ux%u) was copied into its "
                    "task window (rows %d to %d, band %zu of %zu).",
                    display_id, width, height, top, top + static_cast<int32_t>(rows), band + 1,
                    bands.size());
                return false;
            case dsx::CopyEnd::Hung:
                /* The GPU may still run the command buffer: it and its fence are never used
                 * again, and the next frame makes new ones. */
                ERR("Copying a frame of display %u (%ux%u) into its task window (rows %d to %d, "
                    "band %zu of %zu) has not finished in %llu ms; the GPU may have hung. The "
                    "copy is given up and the device is checked.",
                    display_id, width, height, top, top + static_cast<int32_t>(rows), band + 1,
                    bands.size(), static_cast<unsigned long long>(band_ns / 1000000ull));
                presenter.pool = VK_NULL_HANDLE;
                presenter.commands = VK_NULL_HANDLE;
                presenter.fence = VK_NULL_HANDLE;
                return false;
        }
    }
    if (took_ns > dsx::kCopySlowNs && slow_copy_may_log()) {
        WARN("Copying a frame of display %u (%ux%u, in %zu band(s)) into its task window took "
             "%llu ms.",
             display_id, width, height, bands.size(),
             static_cast<unsigned long long>(took_ns / 1000000ull));
    }
    return true;
}

namespace {

/* Copies the frame into the display's next dmabuf on the GPU. False when it cannot, and the
 * frame is read back instead. */
bool present_dmabuf(PixelPresenter& presenter, uint32_t display_id, const PendingFrame& frame) {
    VkEmulation* emu = emulation();
    FrameBuffer* fb = FrameBuffer::getFB();
    if (!emu || !fb) {
        return false;
    }
    auto keep_alive = fb->findColorBuffer(frame.color_buffer);
    if (!keep_alive) {
        return true;
    }
    const uint32_t width = keep_alive->getWidth();
    const uint32_t height = keep_alive->getHeight();
    if (width == 0 || height == 0 || width > kMaxSide || height > kMaxSide) {
        return true;
    }
    Display& display = presenter.displays[display_id];
    if (display.shown_as != frame.shown_as) {
        /* The task turned secure, or no longer is: its frames go into images of their own. */
        for (Slot& old : display.slots) {
            destroy_slot(*emu, old);
        }
        display.shown_as = frame.shown_as;
    }
    const uint32_t index = display.next;
    Slot& slot = display.slots[index];
    if (slot.width != width || slot.height != height) {
        destroy_slot(*emu, slot);
        if (!export_slot(*emu, presenter, frame.shown_as, index, width, height, &slot)) {
            return false;
        }
    }
    if (!ensure_commands(*emu, presenter)) {
        log_once("could not set up the Vulkan commands that copy frames into task windows");
        return false;
    }
    std::unique_ptr<BorrowedImageInfoVk> source = emu->borrowColorBufferForDisplay(frame.color_buffer);
    if (!source) {
        return true;
    }
    uint32_t content_width = frame.width ? frame.width : width;
    uint32_t content_height = frame.height ? frame.height : height;
    content_width = std::min(std::min(content_width, width), source->imageCreateInfo.extent.width);
    content_height =
        std::min(std::min(content_height, height), source->imageCreateInfo.extent.height);
    if (content_width == 0 || content_height == 0) {
        return true;
    }
    const uint32_t family = emu->getQueueFamilyIndex();

    CopyBarriers barriers;
    gfxstream::vk::addNeededBarriersToUseBorrowedImage(
        *source, family, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
        VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, VK_ACCESS_TRANSFER_READ_BIT,
        &barriers.acquire_transfers, &barriers.acquire_layouts, &barriers.release_layouts,
        &barriers.release_transfers);
    barriers.acquire_layouts.push_back(image_barrier(
        slot.image, 0, VK_ACCESS_TRANSFER_WRITE_BIT, VK_IMAGE_LAYOUT_UNDEFINED,
        VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_QUEUE_FAMILY_IGNORED, VK_QUEUE_FAMILY_IGNORED));
    barriers.release_transfers.push_back(image_barrier(
        slot.image, VK_ACCESS_TRANSFER_WRITE_BIT, 0, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        VK_IMAGE_LAYOUT_GENERAL, family, VK_QUEUE_FAMILY_FOREIGN_EXT));
    /* In bands, none of them one GPU job the size of the window. */
    if (!copy_in_bands(*emu, presenter, display_id, source->image, slot.image, content_width,
                       content_height, false, barriers)) {
        return true;
    }
    display.next = (index + 1) % kSlots;
    presenter.delivered++;
    presenter.dmabuf_frame_cb(presenter.context, frame.shown_as, index, content_width,
                              content_height);
    return true;
}

/* Reads the frame back to memory and hands it to the embedder. */
void present_pixels(PixelPresenter& presenter, uint32_t display_id, const PendingFrame& frame) {
    if (!presenter.pixels_cb) {
        return;
    }
    dsx::FrameSize shown;
    if (!read_frame(frame.color_buffer, frame.width, frame.height, presenter.buffer, &shown)) {
        return;
    }
    presenter.delivered++;
    presenter.pixels_cb(presenter.context, frame.shown_as, shown.width, shown.height,
                        presenter.buffer.data());
}

}  // namespace

/* The renderer made a new device after a GPU reset: what was made on the old one went with
 * it, so it is forgotten, not destroyed, and made again as frames come. */
void follow_device(VkEmulation& emu, PixelPresenter& presenter) {
    /* A device being made again may be gone already: nothing is destroyed on it. */
    const uint64_t generation = emu.deviceUsable() ? emu.deviceGeneration() : kNoDevice;
    if (presenter.generation == generation) {
        return;
    }
    presenter.generation = generation;
    presenter.displays.clear();
    host_device_changed(presenter);
    presenter.dmabuf_failed = false;
    presenter.iosurface_failed = false;
    presenter.pool = VK_NULL_HANDLE;
    presenter.commands = VK_NULL_HANDLE;
    presenter.fence = VK_NULL_HANDLE;
    log_once("the renderer made a new Vulkan device after a GPU reset; task windows follow it");
}

namespace {

void present(PixelPresenter& presenter, uint32_t display_id, const PendingFrame& frame) {
    if (VkEmulation* emu = emulation()) {
        /* A lost device is made again before the copy, and none is made while it is used. */
        if (!emu->recoverIfLost()) {
            return;
        }
        auto device_use = emu->useDevice();
        follow_device(*emu, presenter);
        if (present_on_host(presenter, display_id, frame)) {
            return;
        }
        if (presenter.dmabuf_cb && presenter.dmabuf_frame_cb && !presenter.dmabuf_failed) {
            if (present_dmabuf(presenter, display_id, frame)) {
                return;
            }
            presenter.dmabuf_failed = true;
        }
    }
    /* Read back without the device lock: the read makes a lost device again itself. */
    present_pixels(presenter, display_id, frame);
}

void run(PixelPresenter* presenter) {
    for (;;) {
        std::map<uint32_t, PendingFrame> frames;
        std::vector<uint32_t> forget;
        {
            std::unique_lock<std::mutex> lock(presenter->mutex);
            presenter->wake.wait(lock, [presenter] {
                return presenter->stopping || !presenter->pending.empty() ||
                       !presenter->forget.empty();
            });
            if (presenter->stopping) {
                break;
            }
            frames.swap(presenter->pending);
            forget.swap(presenter->forget);
        }
        forget_on_host(*presenter, forget);
        for (uint32_t display_id : forget) {
            presenter->undelivered.erase(display_id);
        }
        for (const auto& [display_id, frame] : frames) {
            dsx::FrameDamage damage = frame.damage;
            auto missed = presenter->undelivered.find(display_id);
            if (missed != presenter->undelivered.end()) {
                damage.unite(missed->second);
                presenter->undelivered.erase(missed);
            }
            const uint64_t before = presenter->delivered;
            {
                dsx::FrameDamageScope scope(damage);
                present(*presenter, display_id, frame);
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
    host_stop(*emu, *presenter);
    for (auto& [display_id, display] : presenter->displays) {
        for (Slot& slot : display.slots) {
            destroy_slot(*emu, slot);
        }
    }
    VulkanDispatch* vk = emu->getDeviceDispatch();
    if (presenter->fence != VK_NULL_HANDLE) {
        vk->vkDestroyFence(emu->getDevice(), presenter->fence, nullptr);
    }
    if (presenter->pool != VK_NULL_HANDLE) {
        vk->vkDestroyCommandPool(emu->getDevice(), presenter->pool, nullptr);
    }
}

void stop_presenter() {
    PixelPresenter* presenter = nullptr;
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
    delete presenter;
}

}  // namespace

int start_presenter(const Handover& handover, void* context) {
    stop_presenter();
    if (!handover.pixels && !(handover.dmabuf && handover.dmabuf_frame) &&
        !(handover.iosurface && handover.iosurface_frame)) {
        return 0;
    }
    if (!FrameBuffer::getFB()) {
        return -1;
    }
    if (!install_hook()) {
        return -1;
    }
    auto* presenter = new PixelPresenter();
    presenter->pixels_cb = handover.pixels;
    presenter->dmabuf_cb = handover.dmabuf;
    presenter->dmabuf_frame_cb = handover.dmabuf_frame;
    presenter->iosurface_cb = handover.iosurface;
    presenter->iosurface_frame_cb = handover.iosurface_frame;
    presenter->context = context;
    presenter->thread = std::thread(run, presenter);
    std::lock_guard<std::mutex> lock(s_presenter_mutex);
    s_presenter = presenter;
    return 0;
}

}  // namespace dsx::display

using dsx::display::emulation;
using dsx::display::Handover;
using dsx::display::s_presenter;
using dsx::display::s_presenter_mutex;
using dsx::display::start_presenter;
using dsx::display::stop_presenter;

extern "C" DSX_GFX_EXPORT int dsx_gfx_set_display_callbacks2(dsx_display_target_fn,
                                                             dsx_display_frame_fn, void*) {
    return -1;
}

extern "C" DSX_GFX_EXPORT int dsx_gfx_set_display_pixels_callback(dsx_display_pixels_fn pixels,
                                                                  void* context) {
    Handover handover;
    handover.pixels = pixels;
    return start_presenter(handover, context);
}

extern "C" DSX_GFX_EXPORT int dsx_gfx_set_display_dmabuf_callbacks(
    dsx_display_dmabuf_fn dmabuf, dsx_display_dmabuf_frame_fn frame,
    dsx_display_pixels_fn fallback, void* context) {
    if (dmabuf && frame && !emulation()) {
        return -1;
    }
    Handover handover;
    handover.pixels = fallback;
    handover.dmabuf = dmabuf;
    handover.dmabuf_frame = frame;
    return start_presenter(handover, context);
}

extern "C" DSX_GFX_EXPORT void dsx_gfx_forget_display(uint32_t display_id) {
    display_id = DSX_TASK_DISPLAY(display_id);
    std::lock_guard<std::mutex> lock(s_presenter_mutex);
    if (s_presenter) {
        std::lock_guard<std::mutex> pending_lock(s_presenter->mutex);
        s_presenter->pending.erase(display_id);
        s_presenter->forget.push_back(display_id);
        s_presenter->wake.notify_one();
    }
}

extern "C" DSX_GFX_EXPORT int dsx_gfx_set_display_top(uint32_t, uint32_t) { return -1; }

/* Direct3D textures are imported on Windows only. */
extern "C" DSX_GFX_EXPORT void dsx_gfx_let_go_texture(uint32_t, void*) {}

extern "C" DSX_GFX_EXPORT int dsx_gfx_get_adapter_luid(uint8_t*) { return -1; }

void dsx_gfx_display_shutdown(void) { stop_presenter(); }

