// Copyright 2026 The DSX Authors
// SPDX-License-Identifier: Apache-2.0
//
// Which pictures an app may use.
//
// The renderer has the pictures (ColorBuffers) of every program of a guest, and calls each by a
// number. A program of the guest's own system, such as its compositor, may use them all. An app's
// stream may use only the pictures its process made, and those another process handed it. That
// process tells the renderer a key, which the descriptor it hands over leads to; whoever has the
// descriptor knows the key by it and says it here.
//
// A stream is an app's where the embedder says so (DirectStream::ofApp). Where it says so of none,
// nothing here refuses anything.

#pragma once

#include <array>
#include <cstdint>
#include <cstring>
#include <mutex>
#include <optional>
#include <unordered_map>
#include <unordered_set>

namespace dsx {

// The key by which rcSetProcessMetadata carries a PictureOffer.
inline constexpr char kPictureOffer[] = "dsx.picture";

using PictureKey = std::array<uint8_t, 16>;

// A picture and its key, as they are sent.
struct PictureOffer {
    uint32_t picture = 0;
    PictureKey key{};

    static constexpr size_t kBytes = sizeof(uint32_t) + sizeof(PictureKey);

    std::array<uint8_t, kBytes> bytes() const {
        std::array<uint8_t, kBytes> out{};
        for (size_t at = 0; at < sizeof(picture); ++at) {
            out[at] = static_cast<uint8_t>(picture >> (8 * at));
        }
        std::memcpy(out.data() + sizeof(picture), key.data(), key.size());
        return out;
    }

    static std::optional<PictureOffer> read(const void* bytes, size_t size) {
        if (!bytes || size != kBytes) return std::nullopt;
        const auto* from = static_cast<const uint8_t*>(bytes);
        PictureOffer offer;
        for (size_t at = 0; at < sizeof(offer.picture); ++at) {
            offer.picture |= static_cast<uint32_t>(from[at]) << (8 * at);
        }
        std::memcpy(offer.key.data(), from + sizeof(offer.picture), offer.key.size());
        return offer;
    }
};

class AppPictures {
public:
    // The app `process` made `picture`.
    void made(uint64_t process, uint32_t picture) {
        std::lock_guard<std::mutex> lock(mutex_);
        pictures_[picture] = Picture{process, std::nullopt, {}};
    }

    // The app `process` says a key. The one that made the picture gives it the key, once; with the
    // same key another may use it.
    void offered(uint64_t process, const PictureOffer& offer) {
        std::lock_guard<std::mutex> lock(mutex_);
        auto found = pictures_.find(offer.picture);
        if (found == pictures_.end() || process == 0) return;
        Picture& picture = found->second;
        if (picture.maker == process) {
            if (!picture.key) picture.key = offer.key;
        } else if (picture.key && *picture.key == offer.key) {
            picture.others.insert(process);
        }
    }

    // Whether the app `process` may use `picture`. One that no app made is none of theirs.
    bool allows(uint64_t process, uint32_t picture) const {
        std::lock_guard<std::mutex> lock(mutex_);
        auto found = pictures_.find(picture);
        return process != 0 && found != pictures_.end() &&
               (found->second.maker == process || found->second.others.count(process) != 0);
    }

    // `picture` is no more.
    void gone(uint32_t picture) {
        std::lock_guard<std::mutex> lock(mutex_);
        pictures_.erase(picture);
    }

    size_t size() const {
        std::lock_guard<std::mutex> lock(mutex_);
        return pictures_.size();
    }

private:
    struct Picture {
        uint64_t maker = 0;
        std::optional<PictureKey> key;
        std::unordered_set<uint64_t> others;
    };
    mutable std::mutex mutex_;
    std::unordered_map<uint32_t, Picture> pictures_;
};

inline AppPictures& appPictures() {
    // Never destroyed: a picture that lives until the program ends says that it goes.
    static AppPictures* const pictures = new AppPictures();
    return *pictures;
}

// Whose stream the calling thread serves. A thread that serves none is the renderer's own.
struct StreamOwner {
    bool isApp = false;
    // The number of the app's process, once the stream said it. Only that process was told it.
    uint64_t process = 0;
};

inline StreamOwner& streamOwner() {
    static thread_local StreamOwner owner;
    return owner;
}

// The stream says which process it is of. An app's says so once.
inline bool processSaid(uint64_t process) {
    StreamOwner& owner = streamOwner();
    if (!owner.isApp) return true;
    if (owner.process != 0) return owner.process == process;
    owner.process = process;
    return true;
}

// Whether the calling thread's stream may use what only the guest's own system does.
inline bool ofTheSystem() { return !streamOwner().isApp; }

inline bool mayUsePicture(uint32_t picture) {
    const StreamOwner& owner = streamOwner();
    return !owner.isApp || appPictures().allows(owner.process, picture);
}

// A picture was made for the calling thread's stream.
inline void pictureMade(uint32_t picture) {
    const StreamOwner& owner = streamOwner();
    if (owner.isApp) appPictures().made(owner.process, picture);
}

// An object of the host was made for an app: the number to keep with it, 0 for one of the
// system's, and whether the calling thread's stream may use an object that has the number.
inline uint64_t objectOwner() {
    const StreamOwner& owner = streamOwner();
    return owner.isApp ? owner.process : 0;
}
inline bool mayUseObject(uint64_t itsOwner) {
    const StreamOwner& owner = streamOwner();
    return !owner.isApp || (owner.process != 0 && itsOwner == owner.process);
}

}  // namespace dsx
