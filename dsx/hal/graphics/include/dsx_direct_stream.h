// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// A guest's command stream handed to the host render thread itself.
//
// gfxstream's render thread reads its guest through a RenderChannel: one thread of the
// embedder reads the socket and queues what came, the render thread takes it from the queue,
// and its replies are queued again for a second thread of the embedder to send. Each call the
// guest waits on (a fence wait, a memory query, a handle it gets back) then wakes three host
// threads in turn, and every byte is copied three times on the way in.
//
// With a direct stream the render thread reads the socket into its own read buffer and writes
// its replies to the socket, so a call the guest waits on wakes one host thread, the one that
// does the work, and nothing is copied between threads. The channel then only carries the
// one empty buffer that wakes the render thread for the change, and its close.
//
// The embedder registers the stream for its channel before it reads anything from the guest,
// and takes it out only after the channel and its render thread are gone.

#pragma once

#include <cstddef>
#include <cstdint>
#include <mutex>
#include <unordered_map>

namespace dsx {

struct DirectStream {
    // Reads up to `count` bytes, waiting with no time limit until at least one comes. Returns
    // how many it read, or a value below 1 once the stream has ended.
    int (*read)(void* user, void* buffer, size_t count) = nullptr;
    // Writes up to `count` bytes. Returns how many it wrote, or a value below 1 on failure.
    int (*write)(void* user, const void* buffer, size_t count) = nullptr;
    void* user = nullptr;
    // It is an app's, which uses its own pictures alone and shows none (dsx_app_pictures.h).
    bool ofApp = false;
};

// Writes all of `size` bytes, as many writes as that takes. False once a write fails.
inline bool writeAll(const DirectStream& stream, const void* buffer, size_t size) {
    const auto* cursor = static_cast<const unsigned char*>(buffer);
    while (size != 0) {
        const int written = stream.write(stream.user, cursor, size);
        if (written <= 0) return false;
        const size_t sent =
            static_cast<size_t>(written) < size ? static_cast<size_t>(written) : size;
        cursor += sent;
        size -= sent;
    }
    return true;
}

// Reads what one call gives into `buffer`, at most `wanted` bytes. Returns how many came, 0
// once the stream has ended.
inline size_t readSome(const DirectStream& stream, void* buffer, size_t wanted) {
    if (wanted == 0) return 0;
    const int read = stream.read(stream.user, buffer, wanted);
    if (read <= 0) return 0;
    return static_cast<size_t>(read) < wanted ? static_cast<size_t>(read) : wanted;
}

// The direct streams of the channels that have one, by channel. The render thread looks its
// channel up once and keeps the answer for as long as it runs.
class DirectStreams {
public:
    void add(const void* channel, const DirectStream* stream) {
        std::lock_guard<std::mutex> lock(mutex_);
        streams_[channel] = stream;
    }
    void remove(const void* channel) {
        std::lock_guard<std::mutex> lock(mutex_);
        streams_.erase(channel);
    }
    const DirectStream* find(const void* channel) const {
        std::lock_guard<std::mutex> lock(mutex_);
        auto it = streams_.find(channel);
        return it == streams_.end() ? nullptr : it->second;
    }
    size_t size() const {
        std::lock_guard<std::mutex> lock(mutex_);
        return streams_.size();
    }

private:
    mutable std::mutex mutex_;
    std::unordered_map<const void*, const DirectStream*> streams_;
};

inline DirectStreams& directStreams() {
    static DirectStreams streams;
    return streams;
}

// What a render thread found for its channel. It asks until it finds one, and once it has one
// it asks no more: the stream outlives the thread.
class DirectStreamLookup {
public:
    const DirectStream* get(const void* channel, const DirectStreams& streams = directStreams()) {
        if (channel != channel_) {
            channel_ = channel;
            found_ = nullptr;
        }
        if (!found_) found_ = streams.find(channel);
        return found_;
    }

private:
    const void* channel_ = nullptr;
    const DirectStream* found_ = nullptr;
};

}  // namespace dsx
