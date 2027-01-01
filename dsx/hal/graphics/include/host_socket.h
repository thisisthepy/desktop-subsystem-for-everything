// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The connected stream socket to one of the host's programs: sound, cameras, sensors, video
// decoding and the graphics renderer.
//
// The guest's kernel, a program of the host itself, has a device for each, /dev/host-<name>, that
// gives such a socket.

#pragma once

#include <fcntl.h>
#include <sys/ioctl.h>
#include <unistd.h>

#include <cerrno>
#include <string>

namespace dsa::device_ports {

// asm/hosted_link.h of the hosted kernel: HOSTED_LINK_CONNECT.
constexpr unsigned int kConnect = _IO('H', 0xd0);

// The socket from the device at `path`, or -1 with errno. ENOENT: there is no such device.
inline int connectToDevice(const char* path) {
    const int device = TEMP_FAILURE_RETRY(open(path, O_RDWR | O_CLOEXEC));
    if (device < 0) {
        return -1;
    }
    const int fd = TEMP_FAILURE_RETRY(ioctl(device, kConnect));
    const int error = errno;
    close(device);
    errno = error;
    return fd;
}

// The socket to the host's program `name`, or -1 with errno.
inline int connectToHost(const char* name) {
    return connectToDevice((std::string("/dev/host-") + name).c_str());
}

}  // namespace dsa::device_ports
