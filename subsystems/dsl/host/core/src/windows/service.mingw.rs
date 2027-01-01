//! The service's part in the windows: the places the guests' compositors reach, and those of the
//! apps that draw with the GPU.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;

use dsl_base_protocol::{GRAPHICS_DRIVER, GRAPHICS_FOLDER, WINDOWS_LINK};
use dsx_hal::graphics_link::LINK_NAME;
use dsx_process::link_listener::{Carries, LinkListener};
use dsx_transport::Listener;

use super::handed::{beside, hand_graphics, hand_windows, Hands, GRAPHICS};
use super::names::RENDERER;
use crate::channels::{self, Caller};
use crate::kernels::Guest;
use crate::looking::Looking;
use crate::parts::{ForKernel, Given, Part, Running};

/// The part of the service that has the guests' windows shown.
#[derive(Default)]
pub struct Windows {
    shown: Option<Shown>,
    /// The folder of the guests' graphics driver, where this computer has a renderer for it.
    driver: Option<PathBuf>,
}

/// What runs while the guest does.
struct Shown {
    state: PathBuf,
    link: (String, String),
    ways: Arc<Hands>,
    hands: Option<JoinHandle<()>>,
}

impl Drop for Shown {
    fn drop(&mut self) {
        self.ways.stop();
        if let Some(hands) = self.hands.take() {
            let _ = hands.join();
        }
    }
}

fn show(state: &Path, looking: &Arc<Looking>) -> Result<Shown, String> {
    let place = channels::link(state, WINDOWS_LINK);
    let mut guests = channels::bind(&place, Carries::Bytes, Caller::Guest)?;
    let ways = Arc::new(Hands::new(state, looking)?);
    let through = Arc::clone(&ways);
    let hands = std::thread::Builder::new()
        .name("dsl-windows".into())
        .spawn(move || hand_windows(&mut guests, &through))
        .map_err(|why| why.to_string())?;
    Ok(Shown {
        state: state.to_owned(),
        link: (WINDOWS_LINK.to_owned(), place),
        ways,
        hands: Some(hands),
    })
}

/// The folder of the guests' graphics driver, when DSL is installed with it and with its renderer,
/// and the computer has a Vulkan for that. Which GPU there is, and whether its driver works, the
/// renderer finds out when the first app draws with it: asking would load the driver now.
fn driver() -> Option<PathBuf> {
    let folder = beside(super::names::GRAPHICS_FOLDER_HERE).ok()?;
    let installed = folder.join(GRAPHICS_DRIVER).is_file() && beside(RENDERER).ok()?.is_file();
    (installed && dsx_renderer::vulkan_driver::has_loader()).then_some(folder)
}

/// What a kernel is given so that apps draw with the GPU: the driver's folder, and that the
/// renderer takes memory of the kernel's own.
fn graphics(folder: &Path) -> Given {
    let options = [
        (
            "--system-folder",
            format!("{GRAPHICS_FOLDER}={}", folder.display()),
        ),
        ("--link-memory", format!("{LINK_NAME}=write")),
    ];
    Given {
        arguments: (options.into_iter())
            .flat_map(|(option, value)| [option.to_owned(), value])
            .collect(),
        ..Given::default()
    }
}

impl Part for Windows {
    fn name(&self) -> &'static str {
        "windows"
    }

    fn prepare(&mut self, running: &Running<'_>) -> Result<Given, String> {
        // The place of a guest before has to be free first.
        self.shown = None;
        match show(running.state, &running.looking) {
            Ok(shown) => self.shown = Some(shown),
            // The distributions run all the same.
            Err(why) => eprintln!("dsl-hostd: the apps have no windows: {why}"),
        }
        self.driver = driver().filter(|_| self.shown.is_some());
        Ok(Given::default())
    }

    fn links(&self) -> Vec<(String, String)> {
        self.shown.iter().map(|shown| shown.link.clone()).collect()
    }

    /// The renderer is a kernel's own: its apps' pictures are called by numbers of that kernel, and
    /// what one kernel's apps do to it the others do not notice.
    fn for_kernel(&self, guest: &Guest) -> Result<ForKernel, String> {
        let mut own = ForKernel::default();
        let Some((shown, folder)) = self.shown.as_ref().zip(self.driver.as_ref()) else {
            return Ok(own);
        };
        let mut places: Vec<LinkListener> = Vec::new();
        for (name, _) in GRAPHICS {
            let place = channels::link_of(&shown.state, guest.number, name);
            places.push(channels::bind(&place, Carries::Bytes, Caller::Guest)?);
            own.links.push((name.to_owned(), place));
        }
        own.at_end.close(places[0].closer());
        own.given = graphics(folder);
        let (ways, kernel) = (Arc::clone(&shown.ways), guest.kernel.clone());
        std::thread::Builder::new()
            .name("dsl-graphics".into())
            .spawn(move || hand_graphics(&mut places, &ways, &kernel))
            .map_err(|why| why.to_string())?;
        Ok(own)
    }

    fn stopped(&mut self) {
        self.shown = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr4_a_kernel_is_told_of_the_driver_and_that_the_renderer_takes_memory() {
        let given = graphics(Path::new(r"C:\DSL\graphics"));
        assert_eq!(
            given.arguments,
            [
                "--system-folder",
                r"graphics-driver=C:\DSL\graphics",
                "--link-memory",
                "graphics-memory=write"
            ]
        );
    }
}
