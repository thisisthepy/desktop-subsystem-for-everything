# Copyright 2026 The DSA Authors
# SPDX-License-Identifier: Apache-2.0

cmake_minimum_required(VERSION 3.22)

# The oldest macOS the renderer's archive is built for: the one the subsystem's macOS app declares
# (LSMinimumSystemVersion in the Info.plist that DSX_GFX_APP_PLIST names, which the subsystem's
# build passes). The program that links the renderer is linked for the same one (the link list
# says it, and sys/build.rs hands it to rustc), so no object in the link is newer than the
# program. It is read before project(), which takes it; other hosts build no macOS archive.
if(CMAKE_HOST_APPLE)
    if(NOT DSX_GFX_APP_PLIST)
        message(FATAL_ERROR "DSX_GFX_APP_PLIST names no Info.plist: the macOS renderer is built "
            "for the macOS the subsystem's app declares")
    endif()
    file(READ "${DSX_GFX_APP_PLIST}" DSX_GFX_APP_PLIST_TEXT)
    if(NOT DSX_GFX_APP_PLIST_TEXT MATCHES
            "<key>LSMinimumSystemVersion</key>[ \t\r\n]*<string>([0-9.]+)</string>")
        message(FATAL_ERROR "the macOS app's Info.plist names no LSMinimumSystemVersion")
    endif()
    set(DSX_GFX_MACOS_TARGET "${CMAKE_MATCH_1}")
    if(DEFINED CMAKE_OSX_DEPLOYMENT_TARGET AND NOT CMAKE_OSX_DEPLOYMENT_TARGET STREQUAL ""
            AND NOT CMAKE_OSX_DEPLOYMENT_TARGET STREQUAL DSX_GFX_MACOS_TARGET)
        message(FATAL_ERROR
            "the renderer is built for macOS ${CMAKE_OSX_DEPLOYMENT_TARGET}, but the macOS app "
            "declares ${DSX_GFX_MACOS_TARGET}: the renderer program would link objects newer "
            "than itself")
    endif()
    set(CMAKE_OSX_DEPLOYMENT_TARGET "${DSX_GFX_MACOS_TARGET}" CACHE STRING
        "The oldest macOS the renderer runs on, as the macOS app declares it" FORCE)
endif()

project(host_gfxstream LANGUAGES C CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_C_STANDARD 11)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)

if(NOT DEFINED SCRATCH_DIR)
    set(SCRATCH_DIR "${CMAKE_CURRENT_SOURCE_DIR}/../../../../.scratch")
endif()
get_filename_component(SCRATCH_DIR "${SCRATCH_DIR}" ABSOLUTE)

set(AEMU_DIR "${SCRATCH_DIR}/aemu")
set(GFXSTREAM_DIR "${SCRATCH_DIR}/gfxstream")
set(ANGLE_DIR "${SCRATCH_DIR}/angle")

if(NOT EXISTS "${AEMU_DIR}/CMakeLists.txt")
    message(FATAL_ERROR "aemu repository not found at ${AEMU_DIR}")
endif()
if(NOT EXISTS "${GFXSTREAM_DIR}/CMakeLists.txt")
    message(FATAL_ERROR "gfxstream repository not found at ${GFXSTREAM_DIR}")
endif()
if(NOT EXISTS "${ANGLE_DIR}/include")
    message(FATAL_ERROR "angle include directory not found at ${ANGLE_DIR}/include")
endif()

if(WIN32)
    add_compile_definitions(
        UNICODE
        _UNICODE
        NOMINMAX
        EMUGL_BUILD
        VK_USE_PLATFORM_WIN32_KHR
        BUILDING_EMUGL_COMMON_SHARED
        _CRT_SECURE_NO_WARNINGS
        _CRT_NONSTDC_NO_DEPRECATE
    )
endif()

# On macOS and Linux, debug information as line tables only, in place of the -g3 gfxstream
# sets for itself: the static archive carries it into the renderer program's link and into a CI artifact
# and cache, where full DWARF with macros would take gigabytes, while neither host's shipped
# the renderer program keeps more (macOS leaves DWARF in the objects; the release build strips it on
# Linux) and a crash's functions and lines stay readable. Windows keeps the full information
# (/Z7), from which the renderer program's PDB is written. The option comes after gfxstream's own
# flags, so it decides the kind.
set(DSX_GFX_DEBUG_INFO "")
if(CMAKE_CXX_COMPILER_ID MATCHES "Clang" AND NOT CMAKE_CXX_SIMULATE_ID STREQUAL "MSVC")
    set(DSX_GFX_DEBUG_INFO -gline-tables-only)
elseif(CMAKE_CXX_COMPILER_ID STREQUAL "GNU")
    set(DSX_GFX_DEBUG_INFO -g1)
endif()
add_compile_options(${DSX_GFX_DEBUG_INFO})

# AEMU base configuration for gfxstream
set(AEMU_COMMON_BUILD_CONFIG "gfxstream" CACHE STRING "" FORCE)
set(BUILD_STANDALONE ON CACHE BOOL "" FORCE)
set(ENABLE_VKCEREAL_TESTS OFF CACHE BOOL "" FORCE)

add_subdirectory("${AEMU_DIR}" aemu_build)

if(WIN32 AND TARGET aemu-base)
    target_link_libraries(aemu-base PRIVATE ws2_32 Shlwapi)
endif()

# Stub and interface libraries expected by gfxstream third-party/CMakeLists.txt
if(NOT TARGET flatbuffers)
    add_library(flatbuffers INTERFACE)
endif()

if(NOT TARGET libdrm_headers)
    add_library(libdrm_headers INTERFACE)
endif()

if(NOT TARGET gfxstream_egl_headers)
    add_library(gfxstream_egl_headers INTERFACE)
    target_include_directories(gfxstream_egl_headers INTERFACE
        "${ANGLE_DIR}/include"
        "${GFXSTREAM_DIR}/include"
    )
endif()

# Options to omit components the renderer does not need
set(ENABLE_VKCEREAL_TESTS OFF CACHE BOOL "" FORCE)
set(BUILD_GRAPHICS_DETECTOR OFF CACHE BOOL "" FORCE)
set(ASTC_CPU_DECODING OFF CACHE BOOL "" FORCE)
set(GFXSTREAM_ENABLE_HOST_TRACING OFF CACHE BOOL "" FORCE)
set(USE_ANGLE_SHADER_PARSER OFF CACHE BOOL "" FORCE)
set(WITH_BENCHMARK OFF CACHE BOOL "" FORCE)
set(VIRGL_RENDERER_UNSTABLE_APIS ON CACHE BOOL "" FORCE)

add_subdirectory("${GFXSTREAM_DIR}" gfxstream_build EXCLUDE_FROM_ALL)

# Stub emulator symbol missing in standalone Windows host build
if(TARGET gfxstream_backend_static)
    target_sources(gfxstream_backend_static PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}/emugl_config_stub.cpp")
    # The render thread's read buffer follows the reply buffer's rule (dsx_reply_buffer.h,
    # patch 0027), in whichever backend ReadBuffer.cpp is built into.
    target_include_directories(gfxstream_backend_static PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}/../include")
endif()

# The renderer's own entry points (dsx_gfx_*), with gfxstream's own entry points beside them.
set(DSX_GFX_SOURCES
    "${CMAKE_CURRENT_SOURCE_DIR}/dsx_gfx_backend.cpp"
    "${CMAKE_CURRENT_SOURCE_DIR}/dsx_gfx_memory.cpp"
    "${CMAKE_CURRENT_SOURCE_DIR}/dsx_gfx_shared_memory.cpp")
# What touches the host system's heaps and threads, and how frames reach the host's windows:
# one file for each host. Windows copies into Direct3D textures; Linux and macOS share the
# presentation that hands frames over as dmabufs or pixels, and macOS adds its IOSurfaces.
if(WIN32)
    list(APPEND DSX_GFX_SOURCES
        "${CMAKE_CURRENT_SOURCE_DIR}/dsx_gfx_display.mingw.cpp"
        "${CMAKE_CURRENT_SOURCE_DIR}/dsx_gfx_heap_trim.mingw.cpp")
elseif(APPLE)
    list(APPEND DSX_GFX_SOURCES
        "${CMAKE_CURRENT_SOURCE_DIR}/dsx_gfx_display_presenter.cpp"
        "${CMAKE_CURRENT_SOURCE_DIR}/dsx_gfx_display.macos.cpp"
        "${CMAKE_CURRENT_SOURCE_DIR}/dsx_gfx_heap_trim.macos.cpp")
else()
    list(APPEND DSX_GFX_SOURCES
        "${CMAKE_CURRENT_SOURCE_DIR}/dsx_gfx_display_presenter.cpp"
        "${CMAKE_CURRENT_SOURCE_DIR}/dsx_gfx_display.linux.cpp"
        "${CMAKE_CURRENT_SOURCE_DIR}/dsx_gfx_heap_trim.linux.cpp")
endif()

# The renderer a subsystem ships: one static library its renderer program links, so the
# installed renderer is a program the subsystem builds and no library sits beside it. It holds
# the same code the shared library gfxstream_backend is linked from: gfxstream's two entry
# point files, the renderer's entry points, and every static library they link, merged into
# one archive (below).
add_library(dsx_gfx_renderer STATIC
    "${GFXSTREAM_DIR}/host/render_api.cpp"
    "${GFXSTREAM_DIR}/host/virtio-gpu-gfxstream-renderer.cpp"
    ${DSX_GFX_SOURCES})
target_link_libraries(dsx_gfx_renderer PUBLIC
    gfxstream_common_utils
    gfxstream_backend_common
    gfxstream_features
    gfxstream_host_tracing
    gfxstream_backend_static)
if(BUILD_STANDALONE)
    target_link_libraries(dsx_gfx_renderer PRIVATE gfxstream-gl-host-common)
endif()
# gfxstream_backend is made in gfxstream's own folder, whose definitions and flags (the
# Vulkan platform, GLM's layout, the unstable renderer API, the debug information) its files
# are compiled with; this target is made here, so it takes them over.
get_directory_property(GFXSTREAM_HOST_DEFINITIONS DIRECTORY "${GFXSTREAM_DIR}/host" COMPILE_DEFINITIONS)
get_directory_property(GFXSTREAM_HOST_OPTIONS DIRECTORY "${GFXSTREAM_DIR}/host" COMPILE_OPTIONS)
target_compile_definitions(dsx_gfx_renderer PRIVATE ${GFXSTREAM_HOST_DEFINITIONS} DSX_GFX_STATIC)
target_compile_options(dsx_gfx_renderer PRIVATE ${GFXSTREAM_HOST_OPTIONS})
foreach(flags CMAKE_CXX_FLAGS CMAKE_CXX_FLAGS_RELEASE)
    get_directory_property(gfxstream_flags DIRECTORY "${GFXSTREAM_DIR}" DEFINITION ${flags})
    set(gfxstream_extra "${gfxstream_flags}")
    if(NOT "${${flags}}" STREQUAL "")
        string(REPLACE "${${flags}}" "" gfxstream_extra "${gfxstream_flags}")
    endif()
    separate_arguments(gfxstream_extra NATIVE_COMMAND "${gfxstream_extra}")
    if(flags STREQUAL "CMAKE_CXX_FLAGS_RELEASE")
        target_compile_options(dsx_gfx_renderer PRIVATE "$<$<CONFIG:Release>:${gfxstream_extra}>")
    else()
        target_compile_options(dsx_gfx_renderer PRIVATE ${gfxstream_extra})
    endif()
endforeach()
# gfxstream's own debug flags came last; the line tables decide here too.
target_compile_options(dsx_gfx_renderer PRIVATE ${DSX_GFX_DEBUG_INFO})
target_include_directories(dsx_gfx_renderer PUBLIC "${CMAKE_CURRENT_SOURCE_DIR}")
# The presentation cuts its copies into bands (dsx_copy_bands.h) and follows the device's
# state (dsx_device_remake.h).
target_include_directories(dsx_gfx_renderer PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}/../include")
# On macOS the frames are copied into the window manager's IOSurfaces, which the
# presentation holds (CFRetain) while it has them imported.
#
# gfxstream's OpenGL translator (EGL_translator_static: MacNative.m) and gl-host-common
# (macTouchOpenGL.m) call OpenGL and CGL directly but name only AppKit and IOSurface:
# gfxstream's own shared library is linked with "-undefined dynamic_lookup", which leaves
# those calls to whatever loaded OpenGL. A program that links the archive must name the
# framework, or its link stops at _glBindTexture, _CGLTexImageIOSurface2D and the rest.
if(APPLE)
    target_link_libraries(dsx_gfx_renderer PRIVATE "-framework CoreFoundation" "-framework OpenGL")
endif()

# The shared library, built only for the renderer's own tests (test_host_renderer.py calls its
# entry points through ctypes). Nothing ships it.
if(TARGET gfxstream_backend)
    target_sources(gfxstream_backend PRIVATE ${DSX_GFX_SOURCES})
    target_include_directories(gfxstream_backend PUBLIC "${CMAKE_CURRENT_SOURCE_DIR}")
    target_include_directories(gfxstream_backend PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}/../include")
    if(APPLE)
        target_link_libraries(gfxstream_backend PRIVATE "-framework CoreFoundation")
    endif()
endif()

# Tests of patches that no renderer has to run for, each a program that ends with 0. They are
# compiled with what the library they are about is compiled with, or they would read other tables.
add_executable(dsx_missing_function_test EXCLUDE_FROM_ALL
    "${CMAKE_CURRENT_SOURCE_DIR}/missing_function_test.cpp")
target_compile_definitions(dsx_missing_function_test PRIVATE VK_GOOGLE_gfxstream)
target_include_directories(dsx_missing_function_test PRIVATE
    "${GFXSTREAM_DIR}/host/vulkan/cereal/common"
    "${GFXSTREAM_DIR}/host/vulkan"
    "${GFXSTREAM_DIR}/host"
    "${GFXSTREAM_DIR}/include")
target_link_libraries(dsx_missing_function_test PRIVATE OpenglRender_vulkan_cereal)
add_executable(dsx_app_pictures_test EXCLUDE_FROM_ALL
    "${CMAKE_CURRENT_SOURCE_DIR}/app_pictures_test.cpp")
target_include_directories(dsx_app_pictures_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}/../include")
find_package(Threads REQUIRED)
target_link_libraries(dsx_app_pictures_test PRIVATE Threads::Threads)
add_executable(dsx_shared_memory_test EXCLUDE_FROM_ALL
    "${CMAKE_CURRENT_SOURCE_DIR}/shared_memory_test.cpp")
target_include_directories(dsx_shared_memory_test PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}/../include")
# Not a test: it says how this computer's driver takes a frame's copy into a window's texture.
set(DSX_GFX_PROBES)
set(DSX_GFX_PROBE_FILES)
if(WIN32)
    add_executable(dsx_window_copy_probe EXCLUDE_FROM_ALL
        "${CMAKE_CURRENT_SOURCE_DIR}/window_copy_probe.mingw.cpp")
    target_include_directories(dsx_window_copy_probe BEFORE PRIVATE
        "${GFXSTREAM_DIR}/common/vulkan/include")
    target_link_libraries(dsx_window_copy_probe PRIVATE d3d11 d3d12 dxgi)
    set(DSX_GFX_PROBES dsx_window_copy_probe)
    set(DSX_GFX_PROBE_FILES "$<TARGET_FILE:dsx_window_copy_probe>")
endif()

# Suppress warning escalation to error for compiler variations
set(SUPPRESS_FLAGS -Wno-error -Wno-c++98-compat -Wno-c++98-compat-pedantic)

if(TARGET gfxstream-vulkan-server)
    target_compile_options(gfxstream-vulkan-server PRIVATE ${SUPPRESS_FLAGS})
    # The decoder keeps what each guest's copy of host-visible memory holds
    # (dsx_shadow_record.h, patch 0020), and the emulation's header names its device's state
    # (dsx_device_remake.h, patch 0021), so whatever includes that header needs the folder too.
    target_include_directories(gfxstream-vulkan-server PUBLIC
        "${CMAKE_CURRENT_SOURCE_DIR}/../include")
endif()
if(TARGET gfxstream_backend_static)
    target_compile_options(gfxstream_backend_static PRIVATE ${SUPPRESS_FLAGS})
endif()
if(TARGET gfxstream_backend)
    target_compile_options(gfxstream_backend PRIVATE ${SUPPRESS_FLAGS})
endif()
target_compile_options(dsx_gfx_renderer PRIVATE ${SUPPRESS_FLAGS})

# The static libraries dsx_gfx_renderer links, itself first, and the system libraries they
# need, collected by walking the link items CMake records for each target. A static library
# keeps a private dependency as $<LINK_ONLY:...> in its interface, and a target linked from
# another folder carries ::@ markers; both are unwrapped or skipped. A shared library in the
# closure would have to be shipped beside the renderer program, so it stops the configuration.
set_property(GLOBAL PROPERTY DSX_GFX_VISITED "")
set_property(GLOBAL PROPERTY DSX_GFX_ARCHIVES "")
set_property(GLOBAL PROPERTY DSX_GFX_OBJECTS "")
set_property(GLOBAL PROPERTY DSX_GFX_BUILT "")
set_property(GLOBAL PROPERTY DSX_GFX_SYSTEM_LIBRARIES "")
set_property(GLOBAL PROPERTY DSX_GFX_FRAMEWORKS "")

include("${CMAKE_CURRENT_SOURCE_DIR}/link_list.cmake")

function(dsx_gfx_collect item)
    if(item MATCHES "^::@" OR item MATCHES "^\\$<INSTALL_INTERFACE:")
        return()
    endif()
    while(item MATCHES "^\\$<(LINK_ONLY|BUILD_INTERFACE|BUILD_LOCAL_INTERFACE):(.*)>$")
        set(item "${CMAKE_MATCH_2}")
    endwhile()
    if(item STREQUAL "")
        return()
    endif()
    if(NOT TARGET "${item}")
        dsx_gfx_add_system_library("${item}")
        return()
    endif()
    get_target_property(aliased "${item}" ALIASED_TARGET)
    if(aliased)
        set(item "${aliased}")
    endif()
    get_property(visited GLOBAL PROPERTY DSX_GFX_VISITED)
    if("${item}" IN_LIST visited)
        return()
    endif()
    set_property(GLOBAL APPEND PROPERTY DSX_GFX_VISITED "${item}")
    get_target_property(type "${item}" TYPE)
    get_target_property(imported "${item}" IMPORTED)
    if(type STREQUAL "STATIC_LIBRARY")
        set_property(GLOBAL APPEND PROPERTY DSX_GFX_ARCHIVES "$<TARGET_LINKER_FILE:${item}>")
    elseif(type STREQUAL "OBJECT_LIBRARY")
        set_property(GLOBAL APPEND PROPERTY DSX_GFX_OBJECTS "$<TARGET_OBJECTS:${item}>")
    elseif(imported AND NOT type STREQUAL "INTERFACE_LIBRARY")
        # A library of the system's, such as the Vulkan loader's link library.
        dsx_gfx_add_system_library("$<TARGET_LINKER_FILE:${item}>")
    elseif(NOT type STREQUAL "INTERFACE_LIBRARY")
        message(FATAL_ERROR
            "the renderer links ${item}, a ${type}, which would have to ship beside the renderer program; "
            "it must be a static library")
    endif()
    if(NOT imported AND (type STREQUAL "STATIC_LIBRARY" OR type STREQUAL "OBJECT_LIBRARY"))
        set_property(GLOBAL APPEND PROPERTY DSX_GFX_BUILT "${item}")
    endif()
    set(properties INTERFACE_LINK_LIBRARIES)
    if(NOT imported AND NOT type STREQUAL "INTERFACE_LIBRARY")
        list(APPEND properties LINK_LIBRARIES)
    endif()
    foreach(property IN LISTS properties)
        get_target_property(links "${item}" ${property})
        if(links)
            foreach(link IN LISTS links)
                dsx_gfx_collect("${link}")
            endforeach()
        endif()
    endforeach()
endfunction()

dsx_gfx_collect(dsx_gfx_renderer)
get_property(DSX_GFX_ARCHIVES GLOBAL PROPERTY DSX_GFX_ARCHIVES)
get_property(DSX_GFX_OBJECTS GLOBAL PROPERTY DSX_GFX_OBJECTS)
get_property(DSX_GFX_BUILT GLOBAL PROPERTY DSX_GFX_BUILT)
dsx_gfx_link_arguments(DSX_GFX_SYSTEM_LIBRARIES)

# Staging distribution target
set(DIST_DIR "${CMAKE_BINARY_DIR}/dist" CACHE PATH "Distribution directory")
set(DSX_GFX_ARCHIVE
    "${DIST_DIR}/lib/${CMAKE_STATIC_LIBRARY_PREFIX}dsx_gfx_backend${CMAKE_STATIC_LIBRARY_SUFFIX}")

# What a program that links the archive must also link, one linker argument a line, in the
# form its linker takes (dsx/hal/graphics/renderer/sys/build.rs reads it).
# On macOS its first line also says which macOS the archive was built for, which the program
# must be linked for too.
list(JOIN DSX_GFX_SYSTEM_LIBRARIES "\n" DSX_GFX_LINK_LINES)
set(DSX_GFX_LINK_HEAD "")
if(APPLE)
    set(DSX_GFX_LINK_HEAD "# macos-deployment-target ${CMAKE_OSX_DEPLOYMENT_TARGET}\n")
endif()
file(GENERATE OUTPUT "${DIST_DIR}/lib/dsx_gfx_backend.link"
    CONTENT "${DSX_GFX_LINK_HEAD}${DSX_GFX_LINK_LINES}\n")

# One archive from all of them. Each tool keeps every member, also those of the same name in
# two libraries: lib.exe (or llvm-lib) on Windows, libtool on macOS, and an ar script
# elsewhere.
if(MSVC OR CMAKE_CXX_SIMULATE_ID STREQUAL "MSVC")
    file(GENERATE OUTPUT "${CMAKE_BINARY_DIR}/dsx_gfx_backend.rsp"
        CONTENT "\"$<JOIN:${DSX_GFX_ARCHIVES};${DSX_GFX_OBJECTS},\"\n\">\"\n")
    set(DSX_GFX_MERGE
        COMMAND "${CMAKE_AR}" /NOLOGO "/OUT:${DSX_GFX_ARCHIVE}"
                "@${CMAKE_BINARY_DIR}/dsx_gfx_backend.rsp")
elseif(APPLE)
    find_program(DSX_GFX_LIBTOOL libtool REQUIRED)
    set(DSX_GFX_MERGE
        COMMAND "${CMAKE_COMMAND}" -E rm -f "${DSX_GFX_ARCHIVE}"
        COMMAND "${DSX_GFX_LIBTOOL}" -static -no_warning_for_no_symbols
                -o "${DSX_GFX_ARCHIVE}" ${DSX_GFX_ARCHIVES} ${DSX_GFX_OBJECTS})
else()
    set(DSX_GFX_MRI "CREATE ${DSX_GFX_ARCHIVE}\nADDLIB $<JOIN:${DSX_GFX_ARCHIVES},\nADDLIB >\n")
    if(DSX_GFX_OBJECTS)
        string(APPEND DSX_GFX_MRI "ADDMOD $<JOIN:${DSX_GFX_OBJECTS},\nADDMOD >\n")
    endif()
    file(GENERATE OUTPUT "${CMAKE_BINARY_DIR}/dsx_gfx_backend.mri"
        CONTENT "${DSX_GFX_MRI}SAVE\nEND\n")
    set(DSX_GFX_MERGE
        COMMAND "${CMAKE_COMMAND}" -E rm -f "${DSX_GFX_ARCHIVE}"
        COMMAND sh -c "\"${CMAKE_AR}\" -M < \"${CMAKE_BINARY_DIR}/dsx_gfx_backend.mri\""
        COMMAND "${CMAKE_AR}" s "${DSX_GFX_ARCHIVE}")
endif()

add_custom_target(dist_host_gfxstream ALL
    COMMAND ${CMAKE_COMMAND} -E make_directory "${DIST_DIR}/lib"
    COMMAND ${CMAKE_COMMAND} -E make_directory "${DIST_DIR}/include/gfxstream"
    ${DSX_GFX_MERGE}
    COMMAND ${CMAKE_COMMAND} -E copy_if_different
        "${CMAKE_CURRENT_SOURCE_DIR}/dsx_gfx_backend.h"
        "${GFXSTREAM_DIR}/host/include/gfxstream/virtio-gpu-gfxstream-renderer.h"
        "${GFXSTREAM_DIR}/host/include/gfxstream/virtio-gpu-gfxstream-renderer-unstable.h"
        "${GFXSTREAM_DIR}/host/include/gfxstream/virtio-gpu-gfxstream-renderer-goldfish.h"
        "${DIST_DIR}/include/gfxstream/"
    DEPENDS dsx_gfx_renderer
    VERBATIM
    COMMAND_EXPAND_LISTS
)
# Every library merged is built first.
add_dependencies(dist_host_gfxstream ${DSX_GFX_BUILT})

# The shared library for the renderer's tests, in its own folder so nothing takes it for what
# ships.
add_custom_target(dist_host_gfxstream_test_library
    COMMAND ${CMAKE_COMMAND} -E make_directory "${DIST_DIR}/test"
    COMMAND ${CMAKE_COMMAND} -E copy_if_different
        "$<TARGET_FILE:gfxstream_backend>"
        "${DIST_DIR}/test/"
    DEPENDS gfxstream_backend
    VERBATIM
)

# The programs above, beside it.
add_custom_target(dist_host_gfxstream_tests
    COMMAND ${CMAKE_COMMAND} -E make_directory "${DIST_DIR}/test"
    COMMAND ${CMAKE_COMMAND} -E copy_if_different
        "$<TARGET_FILE:dsx_missing_function_test>"
        "$<TARGET_FILE:dsx_app_pictures_test>"
        "$<TARGET_FILE:dsx_shared_memory_test>"
        ${DSX_GFX_PROBE_FILES}
        "${DIST_DIR}/test/"
    DEPENDS dsx_missing_function_test dsx_app_pictures_test dsx_shared_memory_test ${DSX_GFX_PROBES}
    VERBATIM
)
add_dependencies(dist_host_gfxstream_test_library dist_host_gfxstream_tests)
