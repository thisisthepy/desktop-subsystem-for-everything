// Copyright 2026 The DSX Authors
// SPDX-License-Identifier: Apache-2.0
//
// Which pictures and objects of the renderer the stream of an app may use (dsx_app_pictures.h).

#include <cstdio>
#include <thread>

#include "dsx_app_pictures.h"

namespace {

int failures = 0;

void expect(bool holds, const char* what) {
    if (holds) return;
    std::fprintf(stderr, "failed: %s\n", what);
    ++failures;
}

constexpr uint32_t kPicture = 0x80000007;
constexpr uint64_t kMaker = 0x1111222233334444;
constexpr uint64_t kOther = 0x5555666677778888;
constexpr dsx::PictureKey kKey = {1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16};

void anAppUsesItsOwnPicturesAlone() {
    dsx::AppPictures pictures;
    expect(!pictures.allows(kMaker, kPicture), "a picture no app made is none of an app's");
    pictures.made(kMaker, kPicture);
    expect(pictures.allows(kMaker, kPicture), "the maker uses its picture");
    expect(!pictures.allows(kOther, kPicture), "another app does not");
    expect(!pictures.allows(0, kPicture), "nor does one that never said who it is");
}

void anAppThatWasHandedAPictureUsesIt() {
    dsx::AppPictures pictures;
    pictures.made(kMaker, kPicture);
    const dsx::PictureKey none{};
    pictures.offered(kOther, {kPicture, none});
    expect(!pictures.allows(kOther, kPicture), "a picture without a key is nobody else's");
    pictures.offered(kMaker, {kPicture, kKey});
    pictures.offered(kOther, {kPicture, none});
    expect(!pictures.allows(kOther, kPicture), "another key opens nothing");
    pictures.offered(kOther, {kPicture, kKey});
    expect(pictures.allows(kOther, kPicture), "the key does");
    expect(pictures.allows(kMaker, kPicture), "and the maker goes on");

    pictures.gone(kPicture);
    expect(!pictures.allows(kOther, kPicture) && pictures.size() == 0, "nothing is left of it");
    pictures.made(kOther, kPicture);
    expect(!pictures.allows(kMaker, kPicture), "the next of that number is another picture");
}

void anOfferIsReadAsItWasSent() {
    const auto bytes = dsx::PictureOffer{kPicture, kKey}.bytes();
    const auto offer = dsx::PictureOffer::read(bytes.data(), bytes.size());
    expect(offer && offer->picture == kPicture && offer->key == kKey, "an offer is read");
    expect(!dsx::PictureOffer::read(bytes.data(), bytes.size() - 1), "a short one is none");
    expect(!dsx::PictureOffer::read(nullptr, bytes.size()), "nothing is none");
}

void aStreamOfTheSystemIsRefusedNothing() {
    dsx::pictureMade(kPicture);
    expect(dsx::appPictures().size() == 0, "its pictures are no app's");
    expect(dsx::ofTheSystem() && dsx::mayUsePicture(kPicture), "it uses every picture");
    expect(dsx::objectOwner() == 0 && dsx::mayUseObject(kMaker), "and every object");
    expect(dsx::processSaid(1) && dsx::processSaid(2), "it may say what it likes");
}

void anAppsStreamIsOfOneProcess() {
    dsx::streamOwner().isApp = true;
    expect(!dsx::ofTheSystem(), "an app is not the system");
    expect(!dsx::mayUseObject(0), "an app without a number has no object");
    expect(dsx::processSaid(kMaker), "it says its process");
    expect(!dsx::processSaid(kOther) && dsx::objectOwner() == kMaker, "and stays that one's");
    expect(dsx::processSaid(kMaker), "it may say the same again");
    expect(dsx::mayUseObject(kMaker), "what it made is its own");
    expect(!dsx::mayUseObject(kOther) && !dsx::mayUseObject(0), "and nothing else");

    dsx::pictureMade(kPicture);
    expect(dsx::mayUsePicture(kPicture), "its picture is its own");
    std::thread([] {
        dsx::streamOwner().isApp = true;
        dsx::processSaid(kOther);
        expect(!dsx::mayUsePicture(kPicture), "and no other app's");
    }).join();
}

}  // namespace

int main() {
    anAppUsesItsOwnPicturesAlone();
    anAppThatWasHandedAPictureUsesIt();
    anOfferIsReadAsItWasSent();
    aStreamOfTheSystemIsRefusedNothing();
    // The calling thread serves an app from here on.
    anAppsStreamIsOfOneProcess();
    if (failures) return 1;
    std::puts("the pictures of apps: ok");
    return 0;
}
