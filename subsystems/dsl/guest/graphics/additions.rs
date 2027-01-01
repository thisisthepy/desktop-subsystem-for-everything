//! What a distribution gets so that its programs find a Vulkan driver, where the host has a renderer.
//!
//! The driver (`driver.sh`) is in a folder of the host that DSL shows only where the renderer is,
//! and reaches it through `/dev/host-graphics`. The distribution's own Vulkan loader finds it by a
//! file in the folder the loader reads, and its own Mesa has OpenGL and OpenGL ES drawn by it
//! (Zink), so a distribution's packages stay as they are. Without a renderer nothing is added, and an
//! app draws with the CPU. This file is part of `dsl-init`.

use crate::shown::{mounted, open_to_all};
use crate::units::Addition;
use dsl_base_protocol::{
    GRAPHICS_DRIVER, GRAPHICS_FOLDER, GRAPHICS_LINK, GRAPHICS_NODE, GRAPHICS_PROCESS_LINK,
};

/// Where the driver's folder is for `dsl-init`, and for a distribution.
const HERE: &str = "/dsl/graphics";
const THERE: &str = "/run/dsl/parts/graphics";
/// What every program the user's systemd starts is told.
const ENVIRONMENT: &str = "/run/environment.d/61-dsl-graphics.conf";
/// The Vulkan the driver has at most, which the loader gives to the programs that ask.
const VERSION: &str = "1.3.0";

pub fn additions() -> Vec<Addition> {
    let device = |link: &str| format!("/dev/host-{link}");
    if !std::path::Path::new(&device(GRAPHICS_LINK)).exists() || !mounted(HERE, GRAPHICS_FOLDER) {
        return Vec::new();
    }
    let links = [device(GRAPHICS_LINK), device(GRAPHICS_PROCESS_LINK)];
    for node in links.iter().map(String::as_str).chain([GRAPHICS_NODE]) {
        open_to_all(node);
    }
    files()
}

fn files() -> Vec<Addition> {
    let file = |path: String, text: String| Addition::File {
        path,
        bytes: text.into_bytes(),
        mode: 0o644,
    };
    let arch = std::env::consts::ARCH;
    vec![
        file(
            format!("/usr/share/vulkan/icd.d/dsl_icd.{arch}.json"),
            format!(
                "{{\n    \"ICD\": {{\n        \"api_version\": \"{VERSION}\",\n        \
                 \"library_path\": \"{THERE}/{GRAPHICS_FOLDER}/{GRAPHICS_DRIVER}\"\n    }},\n    \
                 \"file_format_version\": \"1.0.0\"\n}}\n"
            ),
        ),
        // The X server has no GPU, which Mesa takes for a reason not to use one for OpenGL.
        file(ENVIRONMENT.to_owned(), "LIBGL_KOPPER_DRI2=1\n".to_owned()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr4_without_a_renderer_on_the_host_nothing_is_added() {
        assert_eq!(additions(), []);
    }

    #[test]
    fn l_fr4_the_vulkan_loader_is_told_where_the_driver_is() {
        let files = files();
        let Addition::File { path, bytes, .. } = &files[0] else {
            panic!("{:?}", files[0]);
        };
        assert!(path.starts_with("/usr/share/vulkan/icd.d/") && path.ends_with(".json"));
        let text = std::str::from_utf8(bytes).unwrap();
        let library =
            "\"library_path\": \"/run/dsl/parts/graphics/graphics-driver/libvulkan_dsl.so\"";
        assert!(text.contains(library), "{text}");
        assert_eq!(text.matches('{').count(), text.matches('}').count());
    }
}
