/*
 * Copyright 2026 The DSA Authors
 * SPDX-License-Identifier: Apache-2.0
 */

#ifndef DSX_GFX_BACKEND_H
#define DSX_GFX_BACKEND_H

#include <stddef.h>
#include <stdint.h>

/* The static library the renderer program links exports nothing: a program that exported these would carry
 * an export table no one reads. The shared library the renderer's tests load exports them. */
#if defined(DSX_GFX_STATIC)
#define DSX_GFX_EXPORT
#elif defined(_WIN32)
#define DSX_GFX_EXPORT __declspec(dllexport)
#else
#define DSX_GFX_EXPORT __attribute__((visibility("default")))
#endif

#ifdef __cplusplus
extern "C" {
#endif

/* Reads up to `count` bytes of a guest stream into `buf`. Waits with no time limit until bytes
 * come, so an idle stream wakes nothing. Returns how many were read, or -1 once the stream has
 * ended, failed or been closed by a write of nothing (below). A callback that returns 0 makes
 * the caller ask again at once. The end of a socket (a read of 0 bytes) is -1, never 0: a 0
 * there makes the caller ask again forever. */
typedef int (*dsx_stream_read_fn)(void* user_data, void* buf, size_t count);
/* Writes `count` bytes of `buf` to the guest. Returns how many were written, or -1 once the
 * stream has failed. A write of nothing with a null `buf` closes the stream instead: a read
 * waiting on it, on another thread, returns -1 at once, and so does every later one. The
 * renderer does that when it ends a stream itself (its channel stopped). */
typedef int (*dsx_stream_write_fn)(void* user_data, const void* buf, size_t count);

typedef void (*dsx_post_callback_fn)(void* context,
                                     uint32_t display_id,
                                     int width,
                                     int height,
                                     int ydir,
                                     int format,
                                     int type,
                                     unsigned char* pixels);

typedef void (*dsx_color_buffer_post_fn)(void* context, uint32_t color_buffer_id);

/* Which GPU the renderer runs on.
 *
 * The embedder may ask for a GPU before dsx_gfx_init. Only a GPU with a graphics queue can
 * match. When none matches, or nothing is asked, gfxstream ranks the GPUs itself: a discrete
 * GPU first, then an integrated one, then the highest Vulkan version. */
#define DSX_GFX_GPU_RANKING 0    /* gfxstream's own ranking */
#define DSX_GFX_GPU_LUID 1       /* the GPU whose VkPhysicalDeviceIDProperties::deviceLUID is `luid` */
#define DSX_GFX_GPU_INTEGRATED 2 /* the first integrated GPU */
#define DSX_GFX_GPU_DISCRETE 3   /* the first discrete GPU */
#define DSX_GFX_GPU_NAME 4       /* the first GPU whose name contains `name`, ignoring case */

/* Asks for the GPU `rule` describes. `luid` (8 bytes, as a Windows LUID) is read only for
 * DSX_GFX_GPU_LUID and `name` (UTF-8) only for DSX_GFX_GPU_NAME. Returns 0 on success, -1
 * when the rule is unknown, its argument is missing, or the renderer is already running. */
DSX_GFX_EXPORT int dsx_gfx_select_gpu(uint32_t rule, const uint8_t* luid, const char* name);

/* The GPU the renderer runs on, and whether it is the one asked for. */
typedef struct dsx_gfx_gpu_info {
    char name[256];          /* VkPhysicalDeviceProperties::deviceName, UTF-8 */
    uint32_t device_type;    /* VkPhysicalDeviceType */
    uint8_t luid[8];         /* valid when luid_valid is 1 */
    int32_t luid_valid;
    int32_t preference_matched; /* 1: the GPU asked for; 0: none matched, so ranked; -1: none asked */
} dsx_gfx_gpu_info;

/* Fills `info`. Returns 0 on success, -1 when the renderer is not initialised. */
DSX_GFX_EXPORT int dsx_gfx_get_gpu_info(dsx_gfx_gpu_info* info);

/* Where the renderer's warnings ('W'), errors ('E') and fatal errors ('F') go: one line each,
 * from any thread, with the source file and line first. A fatal error is passed on before
 * the renderer acts on it, so the embedder's log says why even when the process then ends.
 * Set it before dsx_gfx_init to see what the start says; NULL stops it. */
typedef void (*dsx_gfx_log_fn)(void* context, char severity, const char* message);
DSX_GFX_EXPORT void dsx_gfx_set_log_callback(dsx_gfx_log_fn cb, void* context);

/* The name of the program the renderer runs in, as the subsystem calls it: the renderer's own
 * threads are named after it ("<program>-trim") and the lines it writes to standard error start
 * with it. Set it before dsx_gfx_init; until then the renderer goes by "dsx-gfx". At most 63
 * characters are kept. */
DSX_GFX_EXPORT void dsx_gfx_set_program_name(const char* program);

/* A GPU reset loses every Vulkan device on the GPU. The renderer then answers the guest's
 * calls on its lost devices with VK_ERROR_DEVICE_LOST, so the guest can make new ones, and
 * makes its own device again, with every color buffer at its size, on a thread of its own:
 * until it is back, what needs it fails at once. dsx_gfx_device_losses says how many times
 * the renderer found its device lost (it counts up the moment it does), and
 * dsx_gfx_device_generation how many times it has made its device again.
 *
 * dsx_gfx_simulate_device_loss makes every device's queue and fence calls fail with
 * VK_ERROR_DEVICE_LOST, as a reset does, so a test can see this on any driver. Returns 0, or
 * -1 when the renderer is not running. */
DSX_GFX_EXPORT int dsx_gfx_simulate_device_loss(void);
DSX_GFX_EXPORT uint64_t dsx_gfx_device_generation(void);
DSX_GFX_EXPORT uint64_t dsx_gfx_device_losses(void);

/* Calls cb(context) each time dsx_gfx_device_losses or dsx_gfx_device_generation changes, or what
 * dsx_gfx_get_guest_holders lists, on the renderer thread that changed it, so the embedder reads
 * them then rather than looking again and again. The call must return at once (wake a thread, nothing more). NULL stops it.
 * It may be set before dsx_gfx_init. */
typedef void (*dsx_gfx_device_state_fn)(void* context);
DSX_GFX_EXPORT void dsx_gfx_set_device_state_callback(dsx_gfx_device_state_fn cb, void* context);

/* gfxstream renderer features to set beside the backend's own, as a comma-separated list of
 * `Name:enabled` or `Name:disabled` (gfxstream's STREAM_RENDERER_PARAM_RENDERER_FEATURES).
 * The embedder sets them before dsx_gfx_init for the Vulkan implementation it chose: on Dozen
 * (Vulkan on Direct3D 12) without VK_EXT_external_memory_host it turns
 * VulkanAllocateHostMemory off. Returns 0, or -1 when the renderer is already running or the
 * list is too long. NULL or "" clears them. */
DSX_GFX_EXPORT int dsx_gfx_set_renderer_features(const char* features);

/* Initializes the host gfxstream renderer (Vulkan only, surfaceless). */
DSX_GFX_EXPORT int dsx_gfx_init(uint32_t width, uint32_t height);

/* Shuts down the host gfxstream renderer. */
DSX_GFX_EXPORT void dsx_gfx_teardown(void);

/* Serves an accepted command stream (port 5566) on a render channel whose render thread
 * reads the guest through `read_cb` and answers through `write_cb` itself, so a call the guest
 * waits on wakes that one thread. The calling thread sleeps until the stream ends, then closes
 * it (a write of nothing) and returns once the render thread has finished: no callback is
 * called after this returns. Returns 0 when the stream terminates cleanly.
 */
DSX_GFX_EXPORT int dsx_gfx_serve_stream(dsx_stream_read_fn read_cb,
                                       dsx_stream_write_fn write_cb,
                                       void* user_data);

/* The same for the stream of an app, where the embedder can tell it from one of the guest's own
 * system. The app may use the pictures its process made and those it has the key of
 * (dsx_app_pictures.h), and no display. */
DSX_GFX_EXPORT int dsx_gfx_serve_app_stream(dsx_stream_read_fn read_cb,
                                            dsx_stream_write_fn write_cb,
                                            void* user_data);

/* Serves a process pipe connection (port 5567) by performing the puid
 * handshake (expecting confirm code 100, replying with a unique 64-bit puid,
 * drawn at random: a stream that says it is of that process)
 * and waiting for client disconnect before destroying process objects.
 * A connection that starts with 101 instead is the guest kernel's: each
 * "DSR1" word on it says it let go of graphics memory the renderer revoked,
 * and wakes the trim (dsx_graphics_memory.h).
 */
DSX_GFX_EXPORT int dsx_gfx_process_pipe(dsx_stream_read_fn read_cb,
                                       dsx_stream_write_fn write_cb,
                                       void* user_data);

/* Generates a unique 64-bit puid and notifies the renderer of process creation. */
DSX_GFX_EXPORT uint64_t dsx_gfx_on_process_create(void);

/* Cleans up per-process graphics objects for the given puid. */
DSX_GFX_EXPORT void dsx_gfx_on_process_destroy(uint64_t puid);

/* Registers a framebuffer post callback called when a frame is ready. */
DSX_GFX_EXPORT int dsx_gfx_set_post_callback(dsx_post_callback_fn cb, void* user_data);

/* Registers a color buffer post callback called when a color buffer is posted. */
DSX_GFX_EXPORT int dsx_gfx_set_color_buffer_post_callback(dsx_color_buffer_post_fn cb, void* user_data);

/* Per-display presentation: how each guest task's frames reach its window.
 *
 * The guest's hwcomposer gives each task a display ID and sets the task's finished frame as
 * that display's color buffer (rcSetDisplayColorBuffer). For each such frame the backend
 * asks the embedder where to put it, copies it there on the GPU, and says when it is there.
 * Nothing is read back to the CPU.
 *
 * The hwcomposer keeps each task's color buffers at the largest size the task can have and
 * composes each frame into their top-left region, so that resizing the task's window does
 * not remake them. It sets the display's size (rcSetDisplayPose) to the frame's size before
 * it sets the frame, and only that region is copied and shown.
 *
 * The display a frame comes on also says whether the frame holds a secure layer
 * (dsx_display_id.h): `display_id` is the task's display, with DSX_DISPLAY_NO_SECURE_LAYER
 * added for a frame known to hold none. The callbacks below are given the ID as it came, for
 * the target as for the frame, so the embedder can keep the two kinds in different memory.
 * Both are one display to the backend: only the newest frame of either waits.
 *
 * The frame must be complete when it is set: the backend copies it on the renderer's queue
 * right away. A composition the host runs for the guest (rcCompose with a display ID) sets
 * the display's color buffer before it composes, so its result shows one frame late.
 */

/* Called on the backend's presentation thread when `display_id` has a new frame in a color
 * buffer of `width` x `height` pixels. Returns a Windows NT handle to a Direct3D 11 texture
 * of exactly that size, in DXGI_FORMAT_R8G8B8A8_UNORM, made with D3D11_RESOURCE_MISC_SHARED_NTHANDLE on
 * the GPU dsx_gfx_get_adapter_luid names, to copy the frame into; or NULL to drop the frame.
 * The handle and its texture stay the embedder's. The renderer imports each handle once and
 * finds it again by its value, so the embedder keeps it open until dsx_gfx_let_go_texture or
 * dsx_gfx_forget_display. */
typedef void* (*dsx_display_target_fn)(void* context,
                                       uint32_t display_id,
                                       uint32_t width,
                                       uint32_t height);

/* Called on the same thread once the frame is in the texture, filling its top-left
 * `width` x `height` pixels, and the GPU has finished copying it. The texture is not written
 * again for this display until this returns. */
typedef void (*dsx_display_frame_fn)(void* context,
                                     uint32_t display_id,
                                     uint32_t width,
                                     uint32_t height);

/* Registers the presentation callbacks; NULLs stop the presentation. Returns 0 on success,
 * -1 when the renderer is not initialised or cannot present on this host. The name carries
 * a 2 because the frame callback gained the frame's size: an embedder built for the older
 * callback does not find this one, rather than calling it with the wrong arguments. */
DSX_GFX_EXPORT int dsx_gfx_set_display_callbacks2(dsx_display_target_fn target,
                                                  dsx_display_frame_fn frame,
                                                  void* context);

/* Called on the backend's presentation thread with `display_id`'s newest frame read back to
 * memory: `width` x `height` pixels, RGBA, 8 bits a channel, rows from the top with no
 * padding. The pixels are valid only during the call. Used where the window system cannot
 * take a Direct3D texture (Linux and macOS). */
typedef void (*dsx_display_pixels_fn)(void* context,
                                      uint32_t display_id,
                                      uint32_t width,
                                      uint32_t height,
                                      const uint8_t* rgba);
/* Registers the read-back presentation; NULL stops it. Returns 0 on success, -1 when the
 * renderer is not initialised. On Windows, while dsx_gfx_set_display_callbacks2 presents, it
 * says where the frames go once the driver refuses the windows' textures, and NULL takes that
 * away; without it, every frame is read back until dsx_gfx_set_display_callbacks2 is called. */
DSX_GFX_EXPORT int dsx_gfx_set_display_pixels_callback(dsx_display_pixels_fn pixels,
                                                       void* context);
/* Zero-copy presentation on Linux: each display's frames are copied on the GPU into a ring of
 * linear images the renderer exports as dmabufs.
 *
 * `dmabuf` is called once for each image of the ring (`slot`, from 0) when it is made: its
 * size, the dmabuf `fd` (the embedder owns it from then on), its row `stride` and `offset` in
 * bytes, its DRM `fourcc` and `modifier`. It returns 0 to take the image, anything else to
 * have the frames read back instead. `frame` is called once a frame is in image `slot`,
 * filling its top-left `width` x `height` pixels. */
typedef int (*dsx_display_dmabuf_fn)(void* context,
                                     uint32_t display_id,
                                     uint32_t slot,
                                     uint32_t width,
                                     uint32_t height,
                                     int fd,
                                     uint32_t stride,
                                     uint32_t offset,
                                     uint32_t fourcc,
                                     uint64_t modifier);
typedef void (*dsx_display_dmabuf_frame_fn)(void* context,
                                            uint32_t display_id,
                                            uint32_t slot,
                                            uint32_t width,
                                            uint32_t height);
/* Registers the dmabuf presentation, with `fallback` taking the frames read back where the
 * driver cannot export a dmabuf or the embedder refuses one. Returns 0 on success, -1 when the
 * renderer is not initialised or the host presents through dsx_gfx_set_display_callbacks2
 * instead (Windows). */
DSX_GFX_EXPORT int dsx_gfx_set_display_dmabuf_callbacks(dsx_display_dmabuf_fn dmabuf,
                                                        dsx_display_dmabuf_frame_fn frame,
                                                        dsx_display_pixels_fn fallback,
                                                        void* context);
/* Zero-copy presentation on macOS: each display's frames are copied on the GPU into an
 * IOSurface the embedder gives, imported into Vulkan through VK_EXT_metal_objects
 * (VkImportMetalIOSurfaceInfoEXT), with a blit that turns the RGBA color buffer into the
 * surface's BGRA.
 *
 * `target` is called on the presentation thread when `display_id` has a new frame in a color
 * buffer of `width` x `height` pixels. It returns an IOSurfaceRef of exactly that size, in
 * 'BGRA' (kCVPixelFormatType_32BGRA), to copy the frame into, or NULL to drop the frame. The
 * renderer holds the surface (CFRetain) while it keeps it imported, so the embedder may let go
 * of it at any time; a surface not returned again is let go of when the display is forgotten
 * or a newer surface takes its place. `frame` is called on the same thread once the frame is
 * in the surface, filling its top-left `width` x `height` pixels, and the GPU has finished
 * the copy; the surface is not written again before the next `target` call returns it.
 * `fallback` takes the frames read back where the Vulkan device cannot import an IOSurface.
 * Returns 0 on success, -1 when the renderer is not initialised or this host has no
 * IOSurfaces (anything but macOS). */
typedef void* (*dsx_display_iosurface_fn)(void* context,
                                          uint32_t display_id,
                                          uint32_t width,
                                          uint32_t height);
typedef void (*dsx_display_iosurface_frame_fn)(void* context,
                                               uint32_t display_id,
                                               uint32_t width,
                                               uint32_t height);
DSX_GFX_EXPORT int dsx_gfx_set_display_iosurface_callbacks(dsx_display_iosurface_fn target,
                                                           dsx_display_iosurface_frame_fn frame,
                                                           dsx_display_pixels_fn fallback,
                                                           void* context);
/* The display's frames are shown nowhere now: the presentation lets go of what it holds for
 * it (on Windows, the Direct3D texture it imported; on macOS, the imported IOSurfaces), so
 * their memory goes back at once. A closed task draws no more frames, so without this the
 * import, and the embedder's texture behind it, would stay until the backend stops. Does
 * nothing when there is nothing to let go of. */
DSX_GFX_EXPORT void dsx_gfx_forget_display(uint32_t display_id);

/* The display's frames start `rows` rows below the top of the embedder's textures from now on,
 * which are that much taller than the frame: the embedder's window has a title bar of its own
 * there, and the guest draws none. The rows above the frame are clear. The sizes the callbacks
 * are given count them. 0 until this is called, and again after dsx_gfx_forget_display. Returns
 * 0, or -1 where the presentation does not do it (Linux, macOS): the frames start at the top. */
DSX_GFX_EXPORT int dsx_gfx_set_display_top(uint32_t display_id, uint32_t rows);

/* The embedder is about to close `texture`, a handle dsx_display_target_fn gave for
 * `display_id` (Windows): the window it belongs to has other textures now. The renderer keeps
 * each texture it was given imported, so that a window's frames can take turns between several
 * without importing them again, until this or dsx_gfx_forget_display says otherwise. Called
 * before the handle is closed, from any thread, also from inside the target callback, whose
 * answer is looked up only after what it let go of is gone. */
DSX_GFX_EXPORT void dsx_gfx_let_go_texture(uint32_t display_id, void* texture);

/* Writes the LUID of the GPU the renderer runs on (8 bytes, as a Windows LUID). Returns 0 on
 * success, -1 when the renderer is not initialised or the driver does not report one. */
DSX_GFX_EXPORT int dsx_gfx_get_adapter_luid(uint8_t luid[8]);

/* Low-level render channel operations */
DSX_GFX_EXPORT void* dsx_gfx_channel_create(void);
DSX_GFX_EXPORT void dsx_gfx_channel_destroy(void* channel);
DSX_GFX_EXPORT int dsx_gfx_channel_write(void* channel, const void* buf, size_t size);
DSX_GFX_EXPORT int dsx_gfx_channel_read(void* channel, void* buf, size_t size, size_t* out_read, uint32_t timeout_ms);
DSX_GFX_EXPORT void dsx_gfx_channel_stop(void* channel);

/* What the renderer holds, by owner: its live Vulkan allocations by kind (memory only the GPU
 * sees, memory the host's CPU maps, which holds the guest's host-visible memory, and memory
 * imported from another API, such as a task window's Direct3D texture), the largest one, and
 * how many guest processes have their process pipe open. The allocations of the renderer's
 * own device (made again after a GPU reset) and of every guest process's device are counted;
 * those made while the renderer started are not. */
typedef struct dsx_gfx_memory_stats {
    uint64_t device_local_bytes;
    uint64_t host_visible_bytes;
    uint64_t imported_bytes;
    uint64_t largest_bytes;
    uint32_t device_local_count;
    uint32_t host_visible_count;
    uint32_t imported_count;
    int32_t guest_processes;
} dsx_gfx_memory_stats;

/* Fills `stats`. Returns 0 on success, -1 when the renderer is not running. */
DSX_GFX_EXPORT int dsx_gfx_get_memory_stats(dsx_gfx_memory_stats* stats);

/* The kinds of dsx_gfx_memory_stats, as the arrays below index them. */
#define DSX_GFX_MEMORY_DEVICE_LOCAL 0
#define DSX_GFX_MEMORY_HOST_VISIBLE 1
#define DSX_GFX_MEMORY_IMPORTED 2
#define DSX_GFX_MEMORY_KINDS 3
/* How many of the guest devices that hold the most the owners name. */
#define DSX_GFX_MEMORY_LARGEST_DEVICES 4

/* The same live allocations by owner, so a log says whose the renderer's GPU memory is: the
 * renderer's own device (the color buffer behind every gralloc buffer: window buffers, hardware
 * bitmaps, decoded video frames, and the task windows' textures imported from Direct3D), and
 * the guest processes' devices (what each guest process allocates through Vulkan itself: its
 * images and buffers, and the copies of its host-visible memory), each by kind; how many guest
 * devices hold memory, and the bytes of the ones that hold the most, largest first. */
typedef struct dsx_gfx_memory_owners {
    uint64_t renderer_bytes[DSX_GFX_MEMORY_KINDS];
    uint64_t guest_bytes[DSX_GFX_MEMORY_KINDS];
    uint64_t largest_guest_device_bytes[DSX_GFX_MEMORY_LARGEST_DEVICES];
    uint32_t renderer_count[DSX_GFX_MEMORY_KINDS];
    uint32_t guest_count[DSX_GFX_MEMORY_KINDS];
    uint32_t guest_devices;
    uint32_t reserved;
} dsx_gfx_memory_owners;

/* Fills `owners`. Returns 0 on success, -1 when the renderer is not running. */
DSX_GFX_EXPORT int dsx_gfx_get_memory_owners(dsx_gfx_memory_owners* owners);

/* One guest device's live allocations: by kind, and of its imports, how much is ColorBuffers
 * (window buffers, hardware bitmaps and video frames it draws into or samples) and how much
 * is grants of the graphics memory shared with the guest (its host-visible memory the guest
 * maps in place). `process` is the renderer's number for the guest process it serves (0 when
 * not known), and `pid` and `name` are who that process said it is (0 and "" when it did
 * not). */
typedef struct dsx_gfx_guest_device {
    uint64_t bytes[DSX_GFX_MEMORY_KINDS];
    uint64_t color_buffer_import_bytes;
    uint64_t grant_bytes;
    uint64_t process;
    uint32_t count[DSX_GFX_MEMORY_KINDS];
    uint32_t color_buffer_imports;
    uint32_t grants;
    uint32_t pid;
    char name[56];
} dsx_gfx_guest_device;

/* Fills `devices` with up to `capacity` guest devices, those that hold the most first, and
 * says in `total` how many there are. Returns 0 on success, -1 when the renderer is not
 * running. */
DSX_GFX_EXPORT int dsx_gfx_get_guest_devices(dsx_gfx_guest_device* devices,
                                             uint32_t capacity,
                                             uint32_t* total);

/* A guest process that has something in the renderer it goes on with: a Vulkan device, or a
 * ColorBuffer it opened, whose content (a hardware bitmap's, a video frame's) may exist nowhere
 * else. `pid`, `uid` and `name` are who the process said it is; `uid` is 0 when it did not say.
 * An embedder that would end an idle renderer looks here first. */
typedef struct dsx_gfx_guest_holder {
    uint32_t pid;
    uint32_t uid;
    int32_t device;        /* 1 while it has a device */
    int32_t color_buffers; /* 1 while it has a ColorBuffer open */
    char name[52];
} dsx_gfx_guest_holder;

/* Fills `holders` with up to `capacity` guest processes that have something in the renderer, and
 * says in `total` how many there are. One that never said who it is (the hwcomposer) is not
 * listed. Returns 0; it may be called at any time. */
DSX_GFX_EXPORT int dsx_gfx_get_guest_holders(dsx_gfx_guest_holder* holders,
                                             uint32_t capacity,
                                             uint32_t* total);

/* Every live ColorBuffer as text, one moment's: a comment line with the count and the bytes,
 * a header line, and one tab-separated line per ColorBuffer, largest first (handle, size,
 * formats, the bytes of its Vulkan memory, reference count, whether it was opened, how long
 * ago it was closed unopened, its age, how long ago it was last a display's frame, its role,
 * the guest process that made it, and the guest processes that hold it open). Writes at most
 * `capacity` bytes, ended with a 0, and returns the bytes the whole text needs with its 0;
 * 0 when the renderer is not running. */
DSX_GFX_EXPORT size_t dsx_gfx_describe_color_buffers(char* out, size_t capacity);

/* Every live allocation on a guest process's device as text, one moment's: a comment line with
 * the count and the bytes, a header line, and one tab-separated line per allocation, the
 * devices that hold the most first and each device's largest first (the device, the guest
 * process it serves, its kind, its bytes, the host memory type's index and flags, the image or
 * buffer it is dedicated to, and why it is what it is: the guest's own, granted from the
 * graphics memory shared with the guest, why it was not granted, or made by the renderer for
 * the device itself). Writes at most `capacity` bytes, ended with a 0, and returns the bytes the
 * whole text needs with its 0; 0 when the renderer is not running. */
DSX_GFX_EXPORT size_t dsx_gfx_describe_guest_allocations(char* out, size_t capacity);

/* What each guest process's Vulkan device costs the renderer beside its allocations, as text,
 * one moment's: one tab-separated line per guest process that made a device or a pipeline (the
 * renderer's number for the process, its pid or 0, how many devices it made, 1 when the next
 * field is known and 0 when not, how many bytes the renderer's private memory grew from the
 * process saying who it is to its first device being ready, how many pipelines it made, how
 * many bytes the private memory grew while they were made, the bytes of its Vulkan
 * allocations, and its name). The growths are the GPU driver's own memory for the process (its
 * instance and device, and what its shader compiler keeps) together with whatever the renderer
 * did in the same spans. Writes at most `capacity` bytes, ended with a 0, and returns the bytes
 * the whole text needs with its 0; 0 when the renderer is not running. */
DSX_GFX_EXPORT size_t dsx_gfx_describe_device_costs(char* out, size_t capacity);

/* Gives back what the renderer keeps and does not use while windows may be shown: what its
 * command pool's buffers grew to, and the free memory every heap keeps committed. Says the
 * renderer's private bytes before and after in `before` and `after` (0 where the system does
 * not say). Returns 0. */
DSX_GFX_EXPORT int dsx_gfx_give_back_spare(uint64_t* before, uint64_t* after);

/* Graphics memory shared with the guest (dsx_graphics_memory.h): the embedder's reservations
 * of the grants table (`grants`, `grants_length` bytes) and the release slots (`slots`), whose
 * first `table_units` units are backed and mapped, its reservation of the data window
 * (`window`, `window_length` bytes), the cap the user's settings set on what the window holds
 * (`cap` bytes, 0 for none: the window is then laid out so that the cap, not a lack of free
 * range, refuses a grant), the pieces of the window the platform backs now
 * (`piece_count` offsets and lengths, from a renderer before this one), and how to back and
 * drop a piece and a unit of the table. `grow(context, offset, length)` backs `length` bytes at
 * `offset` with new memory mapped at `window + offset` and answers 0, or 1 when the cap set in
 * the settings is reached, 2 when the host would not commit the memory, 3 when it failed
 * otherwise; `shrink(context, offset, tell)` drops the piece at `offset`, its pages and commit
 * going back to the host, and with `tell` 0 only unmaps it here. `grow_table(context, unit)`
 * backs the unit `unit` of the table, mapped at `grants + unit * 512 KiB` and
 * `slots + unit * 64 KiB`, and answers as `grow` does; `shrink_table(context, unit, tell)`
 * drops it as `shrink` does. All four are called with no lock of the renderer's held. The
 * renderer then puts a guest's host-visible memory in the window, where the driver imports it,
 * and the guest maps those pages instead of keeping a copy that the stream carries; gralloc
 * buffers' CPU uploads and read backs go through staging grants there too. The reservations
 * must stay valid until this is called again. Returns 0, or -1 when the table is not one the
 * service wrote (nothing is then shared, and every allocation is copied as before). */
typedef int (*dsx_gfx_grow_piece_fn)(void* context, uint64_t offset, uint64_t length);
typedef void (*dsx_gfx_shrink_piece_fn)(void* context, uint64_t offset, int tell);
typedef int (*dsx_gfx_grow_table_fn)(void* context, uint64_t unit);
typedef void (*dsx_gfx_shrink_table_fn)(void* context, uint64_t unit, int tell);
DSX_GFX_EXPORT int dsx_gfx_set_shared_graphics_memory4(
    uint8_t* grants, uint64_t grants_length, uint8_t* slots, uint64_t slots_length,
    uint64_t table_units, uint8_t* window, uint64_t window_length, uint64_t cap,
    const uint64_t* piece_offsets, const uint64_t* piece_lengths, uint32_t piece_count,
    dsx_gfx_grow_piece_fn grow, dsx_gfx_shrink_piece_fn shrink,
    dsx_gfx_grow_table_fn grow_table, dsx_gfx_shrink_table_fn shrink_table, void* context);

/* How much of that memory is granted: to live allocations, and revoked but still held by the
 * guest. `region_bytes` is the window's size; only what is granted or held is backed. */
typedef struct dsx_gfx_shared_memory_stats {
    uint64_t region_bytes;
    uint64_t granted_bytes;
    uint64_t held_bytes;
    uint32_t grants;
    uint32_t reserved;
} dsx_gfx_shared_memory_stats;

/* Fills `stats`, first taking back what the guest has let go of. Returns 0, or -1 when no
 * memory is shared. */
DSX_GFX_EXPORT int dsx_gfx_get_shared_graphics_memory_stats(dsx_gfx_shared_memory_stats* stats);

#ifdef __cplusplus
}
#endif

#endif /* DSX_GFX_BACKEND_H */
