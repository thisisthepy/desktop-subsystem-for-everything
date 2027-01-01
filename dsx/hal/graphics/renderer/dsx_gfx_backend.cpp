/*
 * Copyright 2026 The DSA Authors
 * SPDX-License-Identifier: Apache-2.0
 */

#include "dsx_frame_damage.h"
#include "dsx_gfx_backend.h"
#include "dsx_gfx_display.h"
#include "dsx_gfx_memory.h"

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cstdio>
#include <cstring>
#include <memory>
#include <mutex>
#include <optional>
#include <random>
#include <string>
#include <vector>

#include "aemu/base/system/System.h"
#include "gfxstream/virtio-gpu-gfxstream-renderer.h"
#include "gfxstream/virtio-gpu-gfxstream-renderer-unstable.h"
#include "host-common/logging.h"
#include "host-common/opengles.h"
#include "render-utils/RenderChannel.h"
#include "render-utils/Renderer.h"
#include "FrameBuffer.h"
#include "RenderChannelImpl.h"
#include "RenderThread.h"
#include "RenderThreadInfo.h"
#include "dsx_device_remake.h"
#include "dsx_direct_stream.h"
#include "dsx_graphics_memory.h"
#include "vulkan/VkCommonOperations.h"
#include "vulkan/VkDecoderGlobalState.h"
#include "vulkan/VulkanDispatch.h"

namespace {

static std::atomic<bool> s_initialized{false};
static std::atomic<int> s_live_processes{0};
static std::mutex s_post_cb_mutex;
static dsx_color_buffer_post_fn s_color_buffer_post_cb = nullptr;
static void* s_color_buffer_post_ctx = nullptr;

/* A number for a guest process. It says it on each of its streams, and whoever says it is that
 * process, so nobody else can work it out. */
static uint64_t new_puid() {
    std::random_device random;
    uint64_t puid;
    do {
        puid = static_cast<uint64_t>(random()) << 32 | static_cast<uint32_t>(random());
    } while (puid == 0 || puid == UINT64_MAX);
    return puid;
}

static void dummy_fence_cb(void*, struct stream_renderer_fence*) {}

/* The embedder's renderer features (dsx_gfx_set_renderer_features). */
static std::mutex s_features_mutex;
static std::string s_extra_features;

/* Where the renderer's warnings, errors and fatal errors go: the embedder's log. Without a
 * callback they go to standard error, which a process without a console loses. */
static std::atomic<dsx_gfx_log_fn> s_log_cb{nullptr};
static std::atomic<void*> s_log_ctx{nullptr};

static const char* file_basename(const char* file) {
    if (!file) {
        return "";
    }
    const char* base = file;
    for (const char* at = file; *at; ++at) {
        if (*at == '/' || *at == '\\') {
            base = at + 1;
        }
    }
    return base;
}

static void forward_log(char severity, const char* message) {
    dsx_gfx_log_fn cb = s_log_cb.load();
    if (!cb || !message) {
        return;
    }
    cb(s_log_ctx.load(), severity, message);
}

/* aemu's ERR, WARN and GFXSTREAM_ABORT lines. Verbose and informational lines are left out:
 * the renderer writes some for every resource. */
static void forward_gfxstream_log(char severity, const char* file, unsigned int line,
                                  int64_t /*timestamp_us*/, const char* message) {
    if (severity != 'W' && severity != 'E' && severity != 'F') {
        return;
    }
    char located[2304];
    std::snprintf(located, sizeof(located), "%s:%u: %s", file_basename(file), line,
                  message ? message : "");
    forward_log(severity, located);
}

/* The stream renderer's own stream_renderer_error and stream_renderer_warn lines. */
static void forward_renderer_debug(void*, struct stream_renderer_debug* debug) {
    if (!debug) {
        return;
    }
    if (debug->debug_type == STREAM_RENDERER_DEBUG_ERROR) {
        forward_log('E', debug->message);
    } else if (debug->debug_type == STREAM_RENDERER_DEBUG_WARN) {
        forward_log('W', debug->message);
    }
}

static void internal_on_post(void* context,
                             uint32_t display_id,
                             int width,
                             int height,
                             int ydir,
                             int format,
                             int type,
                             unsigned char* pixels) {
    auto cb = reinterpret_cast<dsx_post_callback_fn>(context);
    if (cb) {
        cb(nullptr, display_id, width, height, ydir, format, type, pixels);
    }
}

struct DsxChannelHolder {
    gfxstream::RenderChannelPtr channel;
};

/* A render channel for one guest stream. The pumps poll the channel rather than wait for
 * its events, but the channel calls its event callback whenever it stops, and the render
 * thread stops it from the host when a guest's command is fatal: with no callback set,
 * that call throws std::bad_function_call out of the render thread and ends the process. */
gfxstream::RenderChannelPtr create_channel(const gfxstream::RendererPtr& renderer) {
    auto channel = renderer->createRenderChannel();
    if (channel) {
        channel->setEventCallback([](gfxstream::RenderChannel::State) {});
    }
    return channel;
}

/* The guest process the calling render thread serves, as the guest named it (rcSetPuid): who
 * a grant of shared graphics memory is for. */
uint64_t render_thread_process() {
    gfxstream::RenderThreadInfo* info = gfxstream::RenderThreadInfo::get();
    return info ? info->m_puid : 0;
}

template <typename T>
bool read_fully(dsx_stream_read_fn read_cb, void* user_data, T* value) {
    size_t received = 0;
    while (received < sizeof(T)) {
        int n = read_cb(user_data, reinterpret_cast<char*>(value) + received, sizeof(T) - received);
        if (n < 0) {
            return false;
        }
        received += static_cast<size_t>(n);
    }
    return true;
}

bool read_bytes(dsx_stream_read_fn read_cb, void* user_data, char* out, size_t size) {
    size_t received = 0;
    while (received < size) {
        int n = read_cb(user_data, out + received, size - received);
        if (n < 0) {
            return false;
        }
        received += static_cast<size_t>(n);
    }
    return true;
}

template <typename T>
bool write_fully(dsx_stream_write_fn write_cb, void* user_data, const T& value) {
    size_t sent = 0;
    while (sent < sizeof(T)) {
        int n = write_cb(user_data, reinterpret_cast<const char*>(&value) + sent, sizeof(T) - sent);
        if (n <= 0) {
            return false;
        }
        sent += static_cast<size_t>(n);
    }
    return true;
}

/* One staging grant for a process without a Vulkan device of its own (the hwcomposer): what
 * its gralloc buffers' CPU uploads go through (dsx_graphics_memory.h). A request for another
 * size lets the last one go first; a size of 0 only lets it go. */
dsx::StagingReply answer_staging(uint64_t puid, uint64_t size,
                                 std::optional<dsx::GraphicsGrant>* held) {
    dsx::GraphicsMemory& memory = dsx::graphicsMemory();
    dsx::StagingReply reply = {};
    if (*held) {
        memory.release((*held)->offset, (*held)->generation);
        held->reset();
    }
    if (size == 0) {
        return reply;
    }
    dsx::GrantRefusal why = dsx::GrantRefusal::NotRefused;
    auto grant = memory.allocate(size, puid, &why);
    if (!grant) {
        static dsx::GraphicsRefusalLog said;
        said.note(why, [](const char* text) {
            char line[200];
            std::snprintf(line, sizeof(line),
                          "graphics memory: a CPU upload goes through the stream: %s", text);
            forward_log('W', line);
        });
        reply.result = -12; /* ENOMEM */
        return reply;
    }
    *held = *grant;
    reply.offset = grant->offset;
    reply.length = grant->length;
    reply.key = grant->key;
    return reply;
}

}  // namespace

/* For the files of the backend that include no gfxstream header. */
void dsx_gfx_log_line(char severity, const char* message) { forward_log(severity, message); }

extern "C" DSX_GFX_EXPORT int dsx_gfx_init(uint32_t width, uint32_t height) {
    if (s_initialized.load(std::memory_order_acquire)) {
        return 0;
    }

    if (width == 0) {
        width = 1280;
    }
    if (height == 0) {
        height = 720;
    }

    static uint64_t s_cookie = 0x534144; /* "DSA" */
    const uint64_t flags = STREAM_RENDERER_FLAGS_USE_VK_BIT | STREAM_RENDERER_FLAGS_USE_SURFACELESS_BIT;

    // The guest reaches us over a stream. For memory the two do not share the
    // guest keeps a copy of host-visible memory and the stream carries its contents. The
    // decoder copies them only when neither GlDirectMem nor VirtioGpuNext is on, and the
    // guest decides from the same features.
    static const char kFeatures[] = "VirtioGpuNext:disabled";
    // The embedder's own, for the Vulkan implementation it chose, after the backend's. The
    // string stays alive for the renderer's whole life: gfxstream reads it during the init.
    static std::string s_all_features;
    {
        std::lock_guard<std::mutex> lock(s_features_mutex);
        s_all_features = kFeatures;
        if (!s_extra_features.empty()) {
            s_all_features += ",";
            s_all_features += s_extra_features;
        }
    }

    struct stream_renderer_param params[] = {
        {STREAM_RENDERER_PARAM_USER_DATA, reinterpret_cast<uint64_t>(&s_cookie)},
        {STREAM_RENDERER_PARAM_FENCE_CALLBACK, reinterpret_cast<uint64_t>(dummy_fence_cb)},
        {STREAM_RENDERER_PARAM_RENDERER_FLAGS, flags},
        {STREAM_RENDERER_PARAM_RENDERER_FEATURES,
         reinterpret_cast<uint64_t>(s_all_features.c_str())},
        {STREAM_RENDERER_PARAM_WIN0_WIDTH, width},
        {STREAM_RENDERER_PARAM_WIN0_HEIGHT, height},
        {STREAM_RENDERER_PARAM_DEBUG_CALLBACK, reinterpret_cast<uint64_t>(forward_renderer_debug)},
    };

    dsx::graphicsOwnerLookup().store(render_thread_process);
    int ret = stream_renderer_init(params, sizeof(params) / sizeof(params[0]));
    if (ret == 0) {
        s_initialized.store(true, std::memory_order_release);
        dsx_gfx_memory_install();
    }
    return ret;
}

extern "C" DSX_GFX_EXPORT int dsx_gfx_set_renderer_features(const char* features) {
    if (s_initialized.load(std::memory_order_acquire)) {
        return -1;
    }
    const std::string text = features ? features : "";
    if (text.size() > 4096) {
        return -1;
    }
    std::lock_guard<std::mutex> lock(s_features_mutex);
    s_extra_features = text;
    return 0;
}

// The program's name. It is set before the renderer starts, and only the threads the start
// makes read it, so it needs no lock.
static char s_program_name[64] = "dsx-gfx";

extern "C" DSX_GFX_EXPORT void dsx_gfx_set_program_name(const char* program) {
    if (!program || s_initialized.load(std::memory_order_acquire)) {
        return;
    }
    std::snprintf(s_program_name, sizeof(s_program_name), "%s", program);
}

const char* dsx_gfx_program_name(void) {
    return s_program_name;
}

extern "C" DSX_GFX_EXPORT void dsx_gfx_set_log_callback(dsx_gfx_log_fn cb, void* context) {
    s_log_ctx.store(context);
    s_log_cb.store(cb);
    set_gfxstream_logger(cb ? forward_gfxstream_log : nullptr);
}

extern "C" DSX_GFX_EXPORT int dsx_gfx_simulate_device_loss(void) {
    if (!s_initialized.load(std::memory_order_acquire)) {
        return -1;
    }
    gfxstream::FrameBuffer* fb = gfxstream::FrameBuffer::getFB();
    if (!fb || !fb->hasEmulationVk()) {
        return -1;
    }
    gfxstream::vk::VkDecoderGlobalState::get()->loseDevicesForTesting();
    fb->getEmulationVk().loseDeviceForTesting();
    return 0;
}

extern "C" DSX_GFX_EXPORT uint64_t dsx_gfx_device_generation(void) {
    if (!s_initialized.load(std::memory_order_acquire)) {
        return 0;
    }
    gfxstream::FrameBuffer* fb = gfxstream::FrameBuffer::getFB();
    if (!fb || !fb->hasEmulationVk()) {
        return 0;
    }
    return fb->getEmulationVk().deviceGeneration();
}

extern "C" DSX_GFX_EXPORT void dsx_gfx_set_device_state_callback(dsx_gfx_device_state_fn cb,
                                                                  void* context) {
    dsx::DeviceStateListener::set(cb, context);
}

extern "C" DSX_GFX_EXPORT uint64_t dsx_gfx_device_losses(void) {
    if (!s_initialized.load(std::memory_order_acquire)) {
        return 0;
    }
    gfxstream::FrameBuffer* fb = gfxstream::FrameBuffer::getFB();
    if (!fb || !fb->hasEmulationVk()) {
        return 0;
    }
    return fb->getEmulationVk().deviceLosses();
}

extern "C" DSX_GFX_EXPORT int dsx_gfx_select_gpu(uint32_t rule, const uint8_t* luid, const char* name) {
    if (s_initialized.load(std::memory_order_acquire)) {
        return -1;
    }
    using Rule = gfxstream::vk::GpuPreference::Rule;
    gfxstream::vk::GpuPreference preference;
    switch (rule) {
        case DSX_GFX_GPU_RANKING:
            preference.rule = Rule::BuiltIn;
            break;
        case DSX_GFX_GPU_LUID:
            if (!luid) {
                return -1;
            }
            preference.rule = Rule::Luid;
            std::memcpy(preference.luid, luid, sizeof(preference.luid));
            break;
        case DSX_GFX_GPU_INTEGRATED:
            preference.rule = Rule::Integrated;
            break;
        case DSX_GFX_GPU_DISCRETE:
            preference.rule = Rule::Discrete;
            break;
        case DSX_GFX_GPU_NAME:
            if (!name || !*name) {
                return -1;
            }
            preference.rule = Rule::Name;
            preference.name = name;
            break;
        default:
            return -1;
    }
    gfxstream::vk::setGpuPreference(preference);
    return 0;
}

extern "C" DSX_GFX_EXPORT int dsx_gfx_get_gpu_info(dsx_gfx_gpu_info* info) {
    if (!info || !s_initialized.load(std::memory_order_acquire)) {
        return -1;
    }
    gfxstream::FrameBuffer* fb = gfxstream::FrameBuffer::getFB();
    if (!fb || !fb->hasEmulationVk()) {
        return -1;
    }
    gfxstream::vk::VkEmulation& emu = fb->getEmulationVk();
    gfxstream::vk::VulkanDispatch* ivk = emu.getInstanceDispatch();
    VkPhysicalDevice device = emu.getPhysicalDevice();

    std::memset(info, 0, sizeof(*info));
    VkPhysicalDeviceProperties properties = {};
    ivk->vkGetPhysicalDeviceProperties(device, &properties);
    std::strncpy(info->name, properties.deviceName, sizeof(info->name) - 1);
    info->device_type = static_cast<uint32_t>(properties.deviceType);

    auto get_properties2 = ivk->vkGetPhysicalDeviceProperties2
                               ? ivk->vkGetPhysicalDeviceProperties2
                               : ivk->vkGetPhysicalDeviceProperties2KHR;
    if (get_properties2) {
        VkPhysicalDeviceIDProperties id_properties = {};
        id_properties.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES;
        VkPhysicalDeviceProperties2 properties2 = {};
        properties2.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2;
        properties2.pNext = &id_properties;
        get_properties2(device, &properties2);
        if (id_properties.deviceLUIDValid) {
            std::memcpy(info->luid, id_properties.deviceLUID, sizeof(info->luid));
            info->luid_valid = 1;
        }
    }
    info->preference_matched = gfxstream::vk::gpuPreferenceMatched();
    return 0;
}

extern "C" DSX_GFX_EXPORT void dsx_gfx_teardown(void) {
    if (!s_initialized.load(std::memory_order_acquire)) {
        return;
    }
    dsx_gfx_display_shutdown();
    dsx_gfx_memory_uninstall();
    stream_renderer_teardown();
    s_initialized.store(false, std::memory_order_release);
}

extern "C" DSX_GFX_EXPORT uint64_t dsx_gfx_on_process_create(void) {
    uint64_t puid = new_puid();
    s_live_processes.fetch_add(1, std::memory_order_relaxed);
    const auto& renderer = android_getOpenglesRenderer();
    if (renderer) {
        renderer->onGuestGraphicsProcessCreate(puid);
    }
    return puid;
}

extern "C" DSX_GFX_EXPORT void dsx_gfx_on_process_destroy(uint64_t puid) {
    const auto& renderer = android_getOpenglesRenderer();
    if (renderer) {
        renderer->cleanupProcGLObjects(puid);
    }
    /* The guest numbers its gralloc buffers from 1 each time the guest starts, and this renderer
     * outlives the guest. With no process left the guest is gone, and the buffers it shared would
     * otherwise be opened again under a new buffer's number, at the old size. */
    if (s_live_processes.fetch_sub(1, std::memory_order_relaxed) == 1) {
        if (gfxstream::FrameBuffer* fb = gfxstream::FrameBuffer::getFB()) {
            fb->dropSharedColorBuffers();
        }
    }
    /* What the process was granted of the shared graphics memory: its Vulkan objects are gone
     * with it, and the granules come back once its file in the guest has closed. */
    dsx::graphicsMemory().releaseOwner(puid);
}

extern "C" DSX_GFX_EXPORT int dsx_gfx_process_pipe(dsx_stream_read_fn read_cb,
                                                  dsx_stream_write_fn write_cb,
                                                  void* user_data) {
    if (!read_cb || !write_cb) {
        return -1;
    }

    int32_t confirm = 0;
    size_t received = 0;
    while (received < sizeof(confirm)) {
        int n = read_cb(user_data, reinterpret_cast<char*>(&confirm) + received, sizeof(confirm) - received);
        if (n < 0) {
            return -1;
        }
        if (n == 0) {
            continue;
        }
        received += static_cast<size_t>(n);
    }

    if (confirm == dsx::kReleaseNotesHello) {
        /* Not a process: the guest kernel, which says on this connection each time it let go
         * of graphics memory the renderer had revoked (dsx_graphics_memory.h). Each note wakes
         * the trim, which takes the memory back; between notes it sleeps. Nothing is answered. */
        uint32_t note = 0;
        while (read_fully(read_cb, user_data, &note)) {
            if (note == dsx::kReleasedNote) {
                dsx_gfx_trim_work();
            }
        }
        return 0;
    }
    if (confirm != 100) {
        return -2;
    }

    /* The process gets its ID before anything else happens on its behalf. The guest's driver
     * waits for this answer with nothing else to go on, so nothing the renderer does for the
     * process (registering it with the FrameBuffer) may stand in front of it. The ID is
     * drawn and needs no lock. The guest uses it only on a command stream it opens after
     * reading it, and that stream looks the process up when its first call arrives, after the
     * registration below. */
    const uint64_t puid = new_puid();
    s_live_processes.fetch_add(1, std::memory_order_relaxed);
    size_t sent = 0;
    while (sent < sizeof(puid)) {
        int n = write_cb(user_data, reinterpret_cast<const char*>(&puid) + sent, sizeof(puid) - sent);
        if (n <= 0) {
            s_live_processes.fetch_sub(1, std::memory_order_relaxed);
            return -3;
        }
        sent += static_cast<size_t>(n);
    }
    {
        const auto& renderer = android_getOpenglesRenderer();
        if (renderer) {
            renderer->onGuestGraphicsProcessCreate(puid);
        }
    }
    dsx_gfx_memory_process_started();

    /* Keep the connection until the client disconnects. A client that knows the renderer
     * shares graphics memory (kGraphicsMemoryExtension) may ask for a staging grant on it;
     * anything else it writes is read and dropped, as before. */
    std::optional<dsx::GraphicsGrant> staging;
    for (;;) {
        uint32_t op = 0;
        if (!read_fully(read_cb, user_data, &op)) {
            break;
        }
        if (op == dsx::kIdentifyRequest) {
            /* Who the process is, for the memory report and the list of who has something here.
             * The rest of the word follows. */
            dsx::ProcessIdentity identity = {};
            char* rest = reinterpret_cast<char*>(&identity) + sizeof(op);
            if (!read_bytes(read_cb, user_data, rest, sizeof(identity) - sizeof(op))) {
                break;
            }
            identity.name[sizeof(identity.name) - 1] = '\0';
            dsx_gfx_memory_process_identified(puid, identity.pid, identity.uid, identity.name);
            continue;
        }
        if (op != dsx::kStagingRequest) {
            continue;
        }
        uint32_t reserved = 0;
        uint64_t size = 0;
        if (!read_fully(read_cb, user_data, &reserved) || !read_fully(read_cb, user_data, &size)) {
            break;
        }
        const dsx::StagingReply reply = answer_staging(puid, size, &staging);
        if (!write_fully(write_cb, user_data, reply)) {
            break;
        }
    }

    dsx_gfx_on_process_destroy(puid);
    dsx_gfx_memory_process_forget(puid);
    dsx_gfx_memory_process_ended();
    return 0;
}

extern "C" DSX_GFX_EXPORT void* dsx_gfx_channel_create(void) {
    const auto& renderer = android_getOpenglesRenderer();
    if (!renderer) {
        return nullptr;
    }
    auto channel = create_channel(renderer);
    if (!channel) {
        return nullptr;
    }
    return new DsxChannelHolder{std::move(channel)};
}

extern "C" DSX_GFX_EXPORT void dsx_gfx_channel_destroy(void* handle) {
    auto* holder = static_cast<DsxChannelHolder*>(handle);
    delete holder;
}

extern "C" DSX_GFX_EXPORT void dsx_gfx_channel_stop(void* handle) {
    if (!handle) {
        return;
    }
    auto* holder = static_cast<DsxChannelHolder*>(handle);
    if (holder->channel) {
        holder->channel->stop();
    }
}

extern "C" DSX_GFX_EXPORT int dsx_gfx_channel_write(void* handle, const void* buf, size_t size) {
    if (!handle || (!buf && size != 0)) {
        return -1;
    }
    auto* holder = static_cast<DsxChannelHolder*>(handle);
    auto& channel = holder->channel;
    if (!channel) {
        return -1;
    }

    const auto* src = static_cast<const char*>(buf);
    gfxstream::RenderChannel::Buffer buffer(src, src + size);
    auto res = channel->tryWrite(std::move(buffer));
    while (res == gfxstream::RenderChannel::IoResult::TryAgain) {
        channel->waitUntilWritable();
        if ((channel->state() & gfxstream::RenderChannel::State::Stopped) != gfxstream::RenderChannel::State::Empty) {
            return -1;
        }
        res = channel->tryWrite(std::move(buffer));
    }
    return res == gfxstream::RenderChannel::IoResult::Ok ? 0 : -1;
}

extern "C" DSX_GFX_EXPORT int dsx_gfx_channel_read(void* handle, void* buf, size_t size, size_t* out_read, uint32_t timeout_ms) {
    if (!handle || !buf || !out_read) {
        return -1;
    }
    auto* holder = static_cast<DsxChannelHolder*>(handle);
    auto& channel = holder->channel;
    if (!channel) {
        return -1;
    }

    gfxstream::RenderChannel::Buffer in_buffer;
    gfxstream::RenderChannel::IoResult res;
    if (timeout_ms == 0) {
        res = channel->tryRead(&in_buffer);
    } else {
        auto wait_us = static_cast<gfxstream::RenderChannel::Duration>(timeout_ms) * 1000;
        auto deadline = android::base::getUnixTimeUs() + wait_us;
        res = channel->readBefore(&in_buffer, deadline);
    }

    if (res == gfxstream::RenderChannel::IoResult::Ok) {
        size_t count = std::min(size, in_buffer.size());
        std::memcpy(buf, in_buffer.data(), count);
        *out_read = count;
        return 0;
    } else if (res == gfxstream::RenderChannel::IoResult::TryAgain) {
        *out_read = 0;
        return 0;
    } else {
        *out_read = 0;
        return -1;
    }
}

/* The guest stream a render thread reads and answers itself (dsx_direct_stream.h). */
struct DirectStreamUser {
    dsx_stream_read_fn read_cb;
    dsx_stream_write_fn write_cb;
    void* user_data;
};

static int direct_stream_read(void* user, void* buf, size_t count) {
    auto* stream = static_cast<DirectStreamUser*>(user);
    int n = 0;
    do {
        n = stream->read_cb(stream->user_data, buf, count);
    } while (n == 0);
    if (n > 0) {
        /* The guest's commands may leave the renderer's trim work (buffers it closed, objects
         * it destroyed): the trim wakes, if it sleeps (dsx_trim_wake.h). */
        dsx_gfx_trim_work();
    }
    return n;
}

static int direct_stream_write(void* user, const void* buf, size_t count) {
    auto* stream = static_cast<DirectStreamUser*>(user);
    return stream->write_cb(stream->user_data, buf, count);
}

static int serve_guest_stream(dsx_stream_read_fn read_cb, dsx_stream_write_fn write_cb,
                              void* user_data, bool of_app) {
    if (!read_cb || !write_cb) {
        return -1;
    }
    const auto& renderer = android_getOpenglesRenderer();
    if (!renderer) {
        return -1;
    }
    auto channel = create_channel(renderer);
    if (!channel) {
        return -2;
    }
    auto* impl = static_cast<gfxstream::RenderChannelImpl*>(channel.get());

    /* The render thread reads the guest's socket and writes its answers there itself: a call
     * the guest waits on wakes that one thread, and no bytes are queued or copied between
     * threads (dsx_direct_stream.h, patch 0053). It is registered before anything is read from
     * the guest, and an empty buffer wakes the render thread, which waits on the channel for
     * the guest's first bytes, so that it takes the stream instead. */
    DirectStreamUser user{read_cb, write_cb, user_data};
    const dsx::DirectStream direct{direct_stream_read, direct_stream_write, &user, of_app};
    dsx::directStreams().add(impl, &direct);
    channel->tryWrite(gfxstream::RenderChannel::Buffer());

    /* This thread sleeps until the channel stops: the guest closed the stream, the renderer
     * ended it (a fatal guest command, a failed write), or the window manager stopped it. Only
     * a reply that went into the channel before the render thread took the stream would wake
     * it earlier; it goes to the guest in order. */
    for (;;) {
        gfxstream::RenderChannel::Buffer out_buf;
        const auto res = channel->tryRead(&out_buf);
        if (res == gfxstream::RenderChannel::IoResult::Ok) {
            if (out_buf.size() > 0 && write_cb(user_data, out_buf.data(), out_buf.size()) < 0) {
                break;
            }
            continue;
        }
        if (res != gfxstream::RenderChannel::IoResult::TryAgain ||
            (channel->state() & gfxstream::RenderChannel::State::Stopped) !=
                gfxstream::RenderChannel::State::Empty) {
            break;
        }
        channel->waitUntilReadable();
    }

    /* Closing the stream ends a read the render thread may still wait in (a write of nothing,
     * dsx_stream_write_fn). The stream's callbacks are not called once the render thread has
     * finished, so only then do they go. */
    channel->stop();
    write_cb(user_data, nullptr, 0);
    impl->renderThread()->waitForFinished();
    dsx::directStreams().remove(impl);
    return 0;
}

extern "C" DSX_GFX_EXPORT int dsx_gfx_serve_stream(dsx_stream_read_fn read_cb,
                                                  dsx_stream_write_fn write_cb,
                                                  void* user_data) {
    return serve_guest_stream(read_cb, write_cb, user_data, false);
}

extern "C" DSX_GFX_EXPORT int dsx_gfx_serve_app_stream(dsx_stream_read_fn read_cb,
                                                       dsx_stream_write_fn write_cb,
                                                       void* user_data) {
    return serve_guest_stream(read_cb, write_cb, user_data, true);
}

extern "C" DSX_GFX_EXPORT int dsx_gfx_set_post_callback(dsx_post_callback_fn cb, void* user_data) {
    const auto& renderer = android_getOpenglesRenderer();
    if (!renderer) {
        return -1;
    }
    if (cb) {
        renderer->setPostCallback(internal_on_post, reinterpret_cast<void*>(cb), false, 0);
    } else {
        renderer->setPostCallback(nullptr, nullptr, false, 0);
    }
    return 0;
}

extern "C" DSX_GFX_EXPORT int dsx_gfx_set_color_buffer_post_callback(dsx_color_buffer_post_fn cb, void* user_data) {
    std::lock_guard<std::mutex> lock(s_post_cb_mutex);
    s_color_buffer_post_cb = cb;
    s_color_buffer_post_ctx = user_data;
    return 0;
}

/* Where the frame whose display callback runs on this thread differs from the frame before
 * it (dsx_frame_damage.h). 1 with the rectangle in `rect` when the guest said; 0 otherwise. */
extern "C" DSX_GFX_EXPORT int dsx_gfx_frame_damage(int32_t* rect) {
    const dsx::FrameDamage& damage = dsx::currentFrameDamage();
    if (!rect || !damage.known) {
        return 0;
    }
    std::copy(damage.rect, damage.rect + 4, rect);
    return 1;
}
