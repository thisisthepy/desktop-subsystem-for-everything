/*
 * Copyright 2026 The DSX Authors
 * SPDX-License-Identifier: Apache-2.0
 *
 * Windows of X11 as Vulkan's surfaces.
 *
 * The guest's X server has no GPU, so a picture of the host's renderer cannot be handed to it. The
 * surface of a window of X11 is a Wayland surface here, which DSL's compositor shows over that
 * window (dsl-x11-window-v1.xml). Vulkan's code for Wayland does all the rest; what is said of the
 * window's size comes from the X server.
 *
 * The driver links nothing of X11: the app that has a window has the libraries loaded.
 */

#include "x11_windows.h"

#include <dlfcn.h>
#include <stdlib.h>
#include <string.h>
#include <wayland-client.h>
#include <xcb/xcb.h>

#include <memory>
#include <mutex>
#include <unordered_map>

#include "dsl-x11-window-v1-client-protocol.h"
#include "gfxstream_vk_entrypoints.h"
#include "gfxstream_vk_private.h"
#include "util/log.h"
#include "wsi_common_entrypoints.h"

// What vulkan_xcb.h and vulkan_xlib.h declare, without the headers of Xlib.
struct XlibSurfaceCreateInfo {
    VkStructureType sType;
    const void* pNext;
    VkFlags flags;
    void* dpy;
    unsigned long window;
};
struct XcbSurfaceCreateInfo {
    VkStructureType sType;
    const void* pNext;
    VkFlags flags;
    xcb_connection_t* connection;
    xcb_window_t window;
};

namespace {

template <typename Call>
Call find(void* library, const char* name) {
    return reinterpret_cast<Call>(dlsym(library, name));
}

// The calls of libxcb that are used.
struct Xcb {
    decltype(&xcb_get_geometry) getGeometry;
    decltype(&xcb_get_geometry_reply) getGeometryReply;
    decltype(&xcb_query_tree) queryTree;
    decltype(&xcb_query_tree_reply) queryTreeReply;

    static const Xcb* get() {
        static const Xcb* const calls = []() -> const Xcb* {
            void* library = dlopen("libxcb.so.1", RTLD_NOW | RTLD_LOCAL);
            if (!library) return nullptr;
            static Xcb made;
            made.getGeometry = find<decltype(made.getGeometry)>(library, "xcb_get_geometry");
            made.getGeometryReply =
                find<decltype(made.getGeometryReply)>(library, "xcb_get_geometry_reply");
            made.queryTree = find<decltype(made.queryTree)>(library, "xcb_query_tree");
            made.queryTreeReply =
                find<decltype(made.queryTreeReply)>(library, "xcb_query_tree_reply");
            const bool all = made.getGeometry && made.getGeometryReply && made.queryTree &&
                             made.queryTreeReply;
            return all ? &made : nullptr;
        }();
        return calls;
    }
};

using Freed = std::unique_ptr<void, decltype(&free)>;

struct Geometry {
    int x = 0;
    int y = 0;
    uint32_t width = 0;
    uint32_t height = 0;
};

bool geometryOf(xcb_connection_t* connection, xcb_window_t window, Geometry* geometry) {
    const Xcb* xcb = Xcb::get();
    auto* reply =
        xcb->getGeometryReply(connection, xcb->getGeometry(connection, window), nullptr);
    if (!reply) return false;
    // A window's place is that of its border's corner, and its content is inside.
    *geometry = {reply->x + reply->border_width, reply->y + reply->border_width, reply->width,
                 reply->height};
    free(reply);
    return true;
}

// Where `window` lies in the window above it that is a child of the root window, which is the one
// the compositor knows.
bool placeOf(xcb_connection_t* connection, xcb_window_t window, xcb_window_t* top, int* x,
             int* y) {
    const Xcb* xcb = Xcb::get();
    *x = *y = 0;
    for (*top = window;;) {
        auto* tree = xcb->queryTreeReply(connection, xcb->queryTree(connection, *top), nullptr);
        if (!tree) return false;
        const Freed freed(tree, &free);
        if (tree->parent == tree->root || tree->parent == XCB_NONE) return true;
        Geometry geometry;
        if (!geometryOf(connection, *top, &geometry)) return false;
        *x += geometry.x;
        *y += geometry.y;
        *top = tree->parent;
    }
}

// This process's own connection to the compositor, for the windows of X11.
struct Compositor {
    wl_display* display = nullptr;
    wl_event_queue* queue = nullptr;
    wl_compositor* compositor = nullptr;
    dsl_x11_window_manager_v1* manager = nullptr;

    static void global(void* data, wl_registry* registry, uint32_t name, const char* interface,
                       uint32_t) {
        auto* self = static_cast<Compositor*>(data);
        if (strcmp(interface, wl_compositor_interface.name) == 0) {
            self->compositor = static_cast<wl_compositor*>(
                wl_registry_bind(registry, name, &wl_compositor_interface, 1));
        } else if (strcmp(interface, dsl_x11_window_manager_v1_interface.name) == 0) {
            self->manager = static_cast<dsl_x11_window_manager_v1*>(
                wl_registry_bind(registry, name, &dsl_x11_window_manager_v1_interface, 1));
        }
    }

    // It stays for as long as the process does. Null when the compositor is not DSL's.
    static Compositor* get() {
        static Compositor* const made = []() -> Compositor* {
            static Compositor self;
            self.display = wl_display_connect(nullptr);
            if (!self.display) return nullptr;
            self.queue = wl_display_create_queue(self.display);
            auto* wrapper =
                static_cast<wl_display*>(wl_proxy_create_wrapper(self.display));
            wl_proxy_set_queue(reinterpret_cast<wl_proxy*>(wrapper), self.queue);
            wl_registry* registry = wl_display_get_registry(wrapper);
            wl_proxy_wrapper_destroy(wrapper);
            static const wl_registry_listener listener = {
                Compositor::global, [](void*, wl_registry*, uint32_t) {}};
            wl_registry_add_listener(registry, &listener, &self);
            wl_display_roundtrip_queue(self.display, self.queue);
            wl_registry_destroy(registry);
            return self.compositor && self.manager ? &self : nullptr;
        }();
        return made;
    }
};

// One window of X11 that Vulkan draws in.
struct Window {
    xcb_connection_t* connection;
    xcb_window_t window;
    wl_surface* surface;
    dsl_x11_window_v1* over;
    // The window above it changed its size since the X server was asked last.
    bool resized = false;
};

struct Chain {
    std::shared_ptr<Window> window;
    VkExtent2D extent;
    // The window has another size than the chain's pictures.
    bool outgrown = false;
};

std::mutex sMutex;
std::unordered_map<VkSurfaceKHR, std::shared_ptr<Window>> sWindows;
std::unordered_map<VkSwapchainKHR, Chain> sChains;

std::shared_ptr<Window> windowOf(VkSurfaceKHR surface) {
    std::lock_guard<std::mutex> lock(sMutex);
    auto found = sWindows.find(surface);
    return found == sWindows.end() ? nullptr : found->second;
}

VkResult makeSurface(VkInstance instance, xcb_connection_t* connection, xcb_window_t window,
                     const VkAllocationCallbacks* allocator, VkSurfaceKHR* surface) {
    Compositor* compositor = Compositor::get();
    if (!compositor || !Xcb::get()) {
        mesa_loge("the compositor shows no pictures over windows of X11");
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    xcb_window_t top;
    int x, y;
    if (!placeOf(connection, window, &top, &x, &y)) {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    auto made = std::make_shared<Window>();
    made->connection = connection;
    made->window = window;
    made->surface = wl_compositor_create_surface(compositor->compositor);
    made->over = dsl_x11_window_manager_v1_show_over(compositor->manager, made->surface, top, x, y);
    static const dsl_x11_window_v1_listener listener = {[](void* data, dsl_x11_window_v1*) {
        static_cast<Window*>(data)->resized = true;
    }};
    dsl_x11_window_v1_add_listener(made->over, &listener, made.get());
    wl_display_flush(compositor->display);

    const VkWaylandSurfaceCreateInfoKHR info = {
        .sType = VK_STRUCTURE_TYPE_WAYLAND_SURFACE_CREATE_INFO_KHR,
        .display = compositor->display,
        .surface = made->surface,
    };
    const VkResult result = wsi_CreateWaylandSurfaceKHR(instance, &info, allocator, surface);
    if (result != VK_SUCCESS) {
        dsl_x11_window_v1_destroy(made->over);
        wl_surface_destroy(made->surface);
        return result;
    }
    std::lock_guard<std::mutex> lock(sMutex);
    sWindows[*surface] = std::move(made);
    return VK_SUCCESS;
}

VKAPI_ATTR VkResult VKAPI_CALL createXcbSurface(VkInstance instance,
                                                const XcbSurfaceCreateInfo* info,
                                                const VkAllocationCallbacks* allocator,
                                                VkSurfaceKHR* surface) {
    return makeSurface(instance, info->connection, info->window, allocator, surface);
}

VKAPI_ATTR VkResult VKAPI_CALL createXlibSurface(VkInstance instance,
                                                 const XlibSurfaceCreateInfo* info,
                                                 const VkAllocationCallbacks* allocator,
                                                 VkSurfaceKHR* surface) {
    using GetConnection = xcb_connection_t* (*)(void*);
    static const GetConnection getConnection = [] {
        void* library = dlopen("libX11-xcb.so.1", RTLD_NOW | RTLD_LOCAL);
        return library ? find<GetConnection>(library, "XGetXCBConnection") : nullptr;
    }();
    if (!getConnection) {
        mesa_loge("libX11-xcb.so.1 is not there, which a window of Xlib's needs");
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    return makeSurface(instance, getConnection(info->dpy),
                       static_cast<xcb_window_t>(info->window), allocator, surface);
}

// Every queue shows pictures in every visual: the compositor takes them as they are.
VKAPI_ATTR VkBool32 VKAPI_CALL xcbSupport(VkPhysicalDevice, uint32_t, xcb_connection_t*,
                                          xcb_visualid_t) {
    return VK_TRUE;
}
VKAPI_ATTR VkBool32 VKAPI_CALL xlibSupport(VkPhysicalDevice, uint32_t, void*, unsigned long) {
    return VK_TRUE;
}

// A window of X11 has a size of its own, unlike a Wayland surface, and its pictures have to have
// that one.
void tellSize(VkSurfaceKHR surface, VkSurfaceCapabilitiesKHR* capabilities) {
    const std::shared_ptr<Window> window = windowOf(surface);
    Geometry geometry;
    if (!window || !geometryOf(window->connection, window->window, &geometry)) return;
    capabilities->currentExtent = {geometry.width, geometry.height};
    capabilities->minImageExtent = capabilities->currentExtent;
    capabilities->maxImageExtent = capabilities->currentExtent;
}

}  // namespace

PFN_vkVoidFunction x11WindowsProcAddr(const char* name) {
#define CALL(vulkan, own)                                    \
    if (strcmp(name, vulkan) == 0) {                         \
        return reinterpret_cast<PFN_vkVoidFunction>(own);    \
    }
    CALL("vkCreateXcbSurfaceKHR", createXcbSurface)
    CALL("vkCreateXlibSurfaceKHR", createXlibSurface)
    CALL("vkGetPhysicalDeviceXcbPresentationSupportKHR", xcbSupport)
    CALL("vkGetPhysicalDeviceXlibPresentationSupportKHR", xlibSupport)
#undef CALL
    return nullptr;
}

extern "C" {

VKAPI_ATTR VkResult VKAPI_CALL gfxstream_vk_GetPhysicalDeviceSurfaceCapabilitiesKHR(
    VkPhysicalDevice physicalDevice, VkSurfaceKHR surface,
    VkSurfaceCapabilitiesKHR* pSurfaceCapabilities) {
    const VkResult result = wsi_GetPhysicalDeviceSurfaceCapabilitiesKHR(physicalDevice, surface,
                                                                        pSurfaceCapabilities);
    if (result == VK_SUCCESS) tellSize(surface, pSurfaceCapabilities);
    return result;
}

VKAPI_ATTR VkResult VKAPI_CALL gfxstream_vk_GetPhysicalDeviceSurfaceCapabilities2KHR(
    VkPhysicalDevice physicalDevice, const VkPhysicalDeviceSurfaceInfo2KHR* pSurfaceInfo,
    VkSurfaceCapabilities2KHR* pSurfaceCapabilities) {
    const VkResult result = wsi_GetPhysicalDeviceSurfaceCapabilities2KHR(
        physicalDevice, pSurfaceInfo, pSurfaceCapabilities);
    if (result == VK_SUCCESS) {
        tellSize(pSurfaceInfo->surface, &pSurfaceCapabilities->surfaceCapabilities);
    }
    return result;
}

VKAPI_ATTR void VKAPI_CALL gfxstream_vk_DestroySurfaceKHR(VkInstance instance,
                                                          VkSurfaceKHR surface,
                                                          const VkAllocationCallbacks* pAllocator) {
    std::shared_ptr<Window> window;
    {
        std::lock_guard<std::mutex> lock(sMutex);
        auto found = sWindows.find(surface);
        if (found != sWindows.end()) {
            window = std::move(found->second);
            sWindows.erase(found);
        }
    }
    wsi_DestroySurfaceKHR(instance, surface, pAllocator);
    if (window) {
        dsl_x11_window_v1_destroy(window->over);
        wl_surface_destroy(window->surface);
        wl_display_flush(Compositor::get()->display);
    }
}

VKAPI_ATTR VkResult VKAPI_CALL gfxstream_vk_CreateSwapchainKHR(
    VkDevice device, const VkSwapchainCreateInfoKHR* pCreateInfo,
    const VkAllocationCallbacks* pAllocator, VkSwapchainKHR* pSwapchain) {
    std::shared_ptr<Window> window = windowOf(pCreateInfo->surface);
    if (window) {
        // The app may have moved what it draws in since.
        xcb_window_t top;
        int x, y;
        if (placeOf(window->connection, window->window, &top, &x, &y)) {
            dsl_x11_window_v1_move(window->over, x, y);
        }
    }
    const VkResult result = wsi_CreateSwapchainKHR(device, pCreateInfo, pAllocator, pSwapchain);
    if (window && result == VK_SUCCESS) {
        std::lock_guard<std::mutex> lock(sMutex);
        sChains[*pSwapchain] = {std::move(window), pCreateInfo->imageExtent};
    }
    return result;
}

VKAPI_ATTR void VKAPI_CALL gfxstream_vk_DestroySwapchainKHR(
    VkDevice device, VkSwapchainKHR swapchain, const VkAllocationCallbacks* pAllocator) {
    {
        std::lock_guard<std::mutex> lock(sMutex);
        sChains.erase(swapchain);
    }
    wsi_DestroySwapchainKHR(device, swapchain, pAllocator);
}

// An app of X11 is told by this that its window has another size, as by any driver of X11's.
VKAPI_ATTR VkResult VKAPI_CALL gfxstream_vk_QueuePresentKHR(VkQueue queue,
                                                            const VkPresentInfoKHR* pPresentInfo) {
    VkResult result = wsi_QueuePresentKHR(queue, pPresentInfo);
    std::lock_guard<std::mutex> lock(sMutex);
    if (sChains.empty()) return result;
    // Reads nothing: what came with the pictures' own events is looked at.
    Compositor* compositor = Compositor::get();
    wl_display_dispatch_queue_pending(compositor->display, compositor->queue);
    for (uint32_t i = 0; i < pPresentInfo->swapchainCount; i++) {
        auto found = sChains.find(pPresentInfo->pSwapchains[i]);
        if (found == sChains.end()) continue;
        Chain& chain = found->second;
        Geometry geometry;
        if (chain.window->resized &&
            geometryOf(chain.window->connection, chain.window->window, &geometry)) {
            chain.window->resized = false;
            chain.outgrown =
                geometry.width != chain.extent.width || geometry.height != chain.extent.height;
        }
        if (!chain.outgrown) continue;
        if (pPresentInfo->pResults && pPresentInfo->pResults[i] == VK_SUCCESS) {
            pPresentInfo->pResults[i] = VK_SUBOPTIMAL_KHR;
        }
        if (result == VK_SUCCESS) result = VK_SUBOPTIMAL_KHR;
    }
    return result;
}

}  // extern "C"
