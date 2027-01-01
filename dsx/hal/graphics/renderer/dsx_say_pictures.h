// Copyright 2026 The DSX Authors
// SPDX-License-Identifier: Apache-2.0
//
// For a test: what a frame has at a few points, said before the frame leaves the renderer. The
// window manager says the same of the texture it is given (say_pictures.rs), so a window without
// its picture shows which of the two lost it. Only where DSX_SAY_PICTURES is set, since each read
// waits for the GPU.

#ifndef DSX_SAY_PICTURES_H
#define DSX_SAY_PICTURES_H

#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <string>

namespace dsx {

inline bool says_pictures() {
    static const bool says = std::getenv("DSX_SAY_PICTURES") != nullptr;
    return says;
}

/* The frames of a window that are read: its first ones, and some once it goes on. */
inline bool says_frame(uint64_t number) {
    return number == 1 || number == 2 || number == 10 || number == 60;
}

/* The pixels of `rgba`, rows without a gap: near the lower left corner, in the middle and near the
 * upper right corner. */
inline std::string points_of(const uint8_t* rgba, uint32_t width, uint32_t height) {
    if (width == 0 || height == 0) return "nothing";
    const uint32_t in = 24;
    const uint32_t right = width - 1, bottom = height - 1;
    const uint32_t points[3][2] = {{in < right ? in : right, bottom > in ? bottom - in : 0},
                                   {width / 2, height / 2},
                                   {right > in ? right - in : 0, in < bottom ? in : bottom}};
    std::string said;
    for (const auto& point : points) {
        const uint8_t* at = rgba + (uint64_t{point[1]} * width + point[0]) * 4;
        char text[48];
        std::snprintf(text, sizeof(text), "%s%u,%u=%02x%02x%02x%02x", said.empty() ? "" : " ",
                      point[0], point[1], at[0], at[1], at[2], at[3]);
        said += text;
    }
    return said;
}

}  // namespace dsx

#endif  // DSX_SAY_PICTURES_H
