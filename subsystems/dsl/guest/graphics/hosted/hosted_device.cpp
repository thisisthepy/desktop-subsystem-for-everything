/*
 * Copyright 2026 The DSX Authors
 * SPDX-License-Identifier: Apache-2.0
 *
 * The buffers the driver shares with other programs of the guest, where there is no virtio-gpu.
 *
 * A picture an app draws is a ColorBuffer of the host's renderer. What the guest's programs hand
 * each other for it is a dma-buf, which only names it (asm/hosted_picture.h). Its inode is the same
 * in every process and never used again while the guest runs, so the ColorBuffer is called by it
 * (dsx_shared_color_buffer.h), and the compositor finds the picture by the descriptor it is handed.
 *
 * Anyone can count inodes, so the renderer has another app use the picture only with its key
 * (dsx_app_pictures.h), which the guest's kernel tells whoever was handed the descriptor.
 */

#include <errno.h>
#include <fcntl.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <unistd.h>

#include <memory>

#include "ExtendedRenderControl.h"
#include "GfxStreamConnectionManager.h"
#include "GfxStreamRenderControl.h"
#include "VirtGpu.h"
#include "dsx_app_pictures.h"
#include "dsx_shared_color_buffer.h"
#include "util/log.h"

namespace {

// The calls about buffers go over the calling thread's own connection. Null while the renderer
// cannot be reached.
ExtendedRCEncoderContext* renderControl() {
    GfxStreamConnectionManager* mgr = GfxStreamConnectionManager::getThreadLocalInstance(
        renderControlGetTransport(), kCapsetGfxStreamVulkan);
    if (!mgr || renderControlInit(mgr, nullptr) != 0) {
        return nullptr;
    }
    return static_cast<ExtendedRCEncoderContext*>(
        mgr->getEncoder(GFXSTREAM_CONNECTION_RENDER_CONTROL));
}

// The format the ColorBuffer has. The compositor asks for the same one for the same buffer, and
// whoever comes first makes it.
uint32_t glFormat(uint32_t virglFormat) {
    switch (virglFormat) {
        case VIRGL_FORMAT_B8G8R8A8_UNORM:
            return 0x80E1;  // GL_BGRA_EXT
        case VIRGL_FORMAT_R8G8B8A8_UNORM:
            return 0x1908;  // GL_RGBA
        case VIRGL_FORMAT_B5G6R5_UNORM:
            return 0x8D62;  // GL_RGB565
        case VIRGL_FORMAT_R16G16B16A16_FLOAT:
            return 0x881A;  // GL_RGBA16F
        case VIRGL_FORMAT_R10G10B10A2_UNORM:
            return 0x6AF9;  // GL_BGR10_A2_ANGLEX, the host's A2B10G10R10
        case VIRGL_FORMAT_R8_UNORM:
            return 0x8229;  // GL_R8
        default:
            return 0;
    }
}

// asm/hosted_picture.h of the guest's kernel.
struct hosted_picture {
    uint64_t size;
    int32_t fd;
    uint32_t flags;
    uint8_t key[16];
};
constexpr unsigned long kMakePicture = _IOWR('d', 0x40, struct hosted_picture);
constexpr unsigned long kLookAtPicture = _IOWR('d', 0x41, struct hosted_picture);

// Asks the render node that stands for the host's GPU.
int askNode(unsigned long request, struct hosted_picture* picture) {
    static const int node = open("/dev/dri/renderD128", O_RDWR | O_CLOEXEC);
    int done;
    do {
        done = ioctl(node, request, picture);
    } while (done < 0 && (errno == EINTR || errno == EAGAIN));
    return done;
}

// A new dma-buf of `size` bytes that names a picture, and its key; or -1.
int makeName(uint64_t size, dsx::PictureKey* key) {
    struct hosted_picture made = {};
    made.size = size;
    if (askNode(kMakePicture, &made) < 0) {
        return -1;
    }
    memcpy(key->data(), made.key, key->size());
    return made.fd;
}

// The key of the picture that `name` was made for. A dma-buf of another kind has none.
bool readKey(int name, dsx::PictureKey* key) {
    struct hosted_picture picture = {};
    picture.fd = name;
    if (askNode(kLookAtPicture, &picture) < 0) {
        return false;
    }
    memcpy(key->data(), picture.key, key->size());
    return true;
}

void sayKey(ExtendedRCEncoderContext* rcEnc, uint32_t handle, const dsx::PictureKey& key) {
    auto bytes = dsx::PictureOffer{handle, key}.bytes();
    rcEnc->rcSetProcessMetadata(rcEnc, const_cast<char*>(dsx::kPictureOffer),
                                reinterpret_cast<RenderControlByte*>(bytes.data()), bytes.size());
}

uint32_t handleOf(int name) {
    struct stat about = {};
    if (fstat(name, &about) != 0) {
        return 0;
    }
    return dsx_shared_color_buffer_handle(static_cast<uint32_t>(about.st_ino));
}

// One reference of this process's to a ColorBuffer, with the dma-buf that names it.
class HostedResource : public VirtGpuResource {
   public:
    HostedResource(int name, uint32_t handle, uint64_t size)
        : mName(name), mHandle(handle), mSize(size) {}

    ~HostedResource() override {
        if (ExtendedRCEncoderContext* rcEnc = renderControl()) {
            rcEnc->rcCloseColorBuffer(rcEnc, mHandle);
        }
        close(mName);
    }

    uint32_t getResourceHandle() const override { return mHandle; }
    uint32_t getBlobHandle() const override { return mHandle; }
    uint64_t getSize() const override { return mSize; }
    // The renderer has answered already.
    int wait() override { return 0; }
    VirtGpuResourceMappingPtr createMapping() override { return nullptr; }

    int exportBlob(struct VirtGpuExternalHandle& handle) override {
        handle.osHandle = fcntl(mName, F_DUPFD_CLOEXEC, 0);
        handle.type = kMemHandleDmabuf;
        return handle.osHandle < 0 ? -errno : 0;
    }

    // Nothing is in the guest's memory.
    int transferFromHost(uint32_t, uint32_t, uint32_t, uint32_t) override { return -ENOSYS; }
    int transferToHost(uint32_t, uint32_t, uint32_t, uint32_t) override { return -ENOSYS; }

   private:
    const int mName;
    const uint32_t mHandle;
    const uint64_t mSize;
};

class HostedDevice : public VirtGpuDevice {
   public:
    explicit HostedDevice(enum VirtGpuCapset capset) : VirtGpuDevice(capset) {}

    // No virtio-gpu: whoever asks sends nothing to it.
    int64_t getDeviceHandle() override { return -1; }

    // What the renderer can do comes over the stream.
    struct VirtGpuCaps getCaps() override { return {}; }

    VirtGpuResourcePtr createBlob(const struct VirtGpuCreateBlob&) override { return nullptr; }
    int execBuffer(struct VirtGpuExecBuffer&, const VirtGpuResource*) override { return -ENOSYS; }

    VirtGpuResourcePtr createResource(uint32_t width, uint32_t height, uint32_t, uint32_t size,
                                      uint32_t virglFormat, uint32_t target, uint32_t) override {
        const uint32_t format = target == PIPE_TEXTURE_2D ? glFormat(virglFormat) : 0;
        if (!format) {
            return nullptr;
        }
        ExtendedRCEncoderContext* rcEnc = renderControl();
        if (!rcEnc) {
            return nullptr;
        }
        dsx::PictureKey key;
        const int name = makeName(size, &key);
        if (name < 0) {
            mesa_loge("no dma-buf can be made for a buffer: %s", strerror(errno));
            return nullptr;
        }
        const uint32_t handle = handleOf(name);
        if (handle) {
            rcEnc->rcCreateColorBufferWithHandle(rcEnc, width, height, format, handle);
            sayKey(rcEnc, handle, key);
        }
        if (!handle || rcEnc->rcOpenColorBuffer2(rcEnc, handle) != 0) {
            mesa_loge("the host made no buffer of %ux%u", width, height);
            close(name);
            return nullptr;
        }
        return std::make_shared<HostedResource>(name, handle, size);
    }

    // The descriptor is the driver's from here on, as Vulkan says of one that was imported.
    VirtGpuResourcePtr importBlob(const struct VirtGpuExternalHandle& imported) override {
        const int name = static_cast<int>(imported.osHandle);
        const uint32_t handle = handleOf(name);
        ExtendedRCEncoderContext* rcEnc = renderControl();
        if (!handle || !rcEnc) {
            return nullptr;
        }
        if (rcEnc->rcOpenColorBuffer2(rcEnc, handle) != 0) {
            // Another app's, unless it is memory of the guest's own or of a program that is gone.
            dsx::PictureKey key;
            if (!readKey(name, &key)) {
                return nullptr;
            }
            sayKey(rcEnc, handle, key);
            if (rcEnc->rcOpenColorBuffer2(rcEnc, handle) != 0) {
                return nullptr;
            }
        }
        return std::make_shared<HostedResource>(name, handle, 0);
    }
};

}  // namespace

VirtGpuDevice* hostedCreateVirtGpuDevice(enum VirtGpuCapset capset) {
    return new HostedDevice(capset);
}

// The kernel has it while the host has a renderer.
bool hostedRenderNode(int64_t* majorOut, int64_t* minorOut) {
    struct stat about = {};
    if (stat("/dev/dri/renderD128", &about) != 0 || !S_ISCHR(about.st_mode)) {
        *majorOut = *minorOut = 0;
        return false;
    }
    *majorOut = major(about.st_rdev);
    *minorOut = minor(about.st_rdev);
    return true;
}
