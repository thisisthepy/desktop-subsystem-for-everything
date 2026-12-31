use crate::System;

/// A part of the system that is installed by itself and has one maker at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Layer {
    /// Foundation, CoreFoundation, and what Swift and Objective-C run on.
    Base,
    /// CoreGraphics, CoreText, Core Animation and Metal.
    Drawing,
    /// The screens of desktop apps: AppKit.
    DesktopApps,
    /// The screens of mobile apps: UIKit.
    MobileApps,
    SwiftUi,
    /// CoreAudio, AVFoundation and VideoToolbox.
    Media,
    /// launchd and the services it starts.
    Services,
    /// WebKit.
    Web,
    /// The app launcher, the Dock, the menu bar and the settings.
    Desktop,
    /// The App Store.
    Store,
}

/// Who made what a layer is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Maker {
    #[default]
    Galapagos,
    Apple,
}

impl Layer {
    pub const ALL: [Layer; 10] = [
        Layer::Base,
        Layer::Drawing,
        Layer::DesktopApps,
        Layer::MobileApps,
        Layer::SwiftUi,
        Layer::Media,
        Layer::Services,
        Layer::Web,
        Layer::Desktop,
        Layer::Store,
    ];

    /// The name of the layer in files. It never changes, because a user's choice is kept by it.
    pub fn key(self) -> &'static str {
        match self {
            Layer::Base => "base",
            Layer::Drawing => "drawing",
            Layer::DesktopApps => "desktop-apps",
            Layer::MobileApps => "mobile-apps",
            Layer::SwiftUi => "swiftui",
            Layer::Media => "media",
            Layer::Services => "services",
            Layer::Web => "web",
            Layer::Desktop => "desktop",
            Layer::Store => "store",
        }
    }

    pub fn from_key(key: &str) -> Option<Layer> {
        Layer::ALL.into_iter().find(|layer| layer.key() == key)
    }

    /// The layers that have to be Apple's for this one to be Apple's, when they come from `system`.
    ///
    /// This is a first guess from what the frameworks are for. Nobody has looked yet at what
    /// Apple's own files ask of each other. Whoever does corrects this list, and nothing else has
    /// to change.
    pub(crate) fn needs(self, system: System) -> &'static [Layer] {
        let screens: &[Layer] = match system {
            System::Ios | System::IPadOs => &[Layer::MobileApps],
            System::MacOs => &[Layer::DesktopApps],
        };
        match self {
            Layer::Base | Layer::Services => &[],
            Layer::Drawing | Layer::Media => &[Layer::Base, Layer::Services],
            Layer::DesktopApps | Layer::MobileApps | Layer::Web => &[Layer::Drawing],
            Layer::SwiftUi | Layer::Desktop => screens,
            Layer::Store => &[Layer::Desktop, Layer::Web],
        }
    }
}
