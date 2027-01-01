//! CUDA joins the service here (`subsystems/dsl/host/cuda/` has the whole of it).
//!
//! On Windows the guest's own libraries reach the host's driver through a service that listens as
//! `/dev/host-cuda`. On Linux the guest has the nodes of the host's driver and the driver's own
//! library, from the folders of the host it is in. Without a driver, and on every other host, the
//! part adds nothing, and the guest has no such library.
//!
//! The guest's own libraries stay files of the Windows host, beside this program, and the guest is
//! shown their folder only where the driver is: another host has nothing of them in its memory.

use crate::parts::{Given, Part, Running};
use dsl_host_cuda::driver;
use std::path::{Path, PathBuf};

/// The part, with the service it answers the guest by.
#[derive(Default)]
pub struct Cuda {
    #[cfg(windows)]
    service: Option<dsl_host_cuda::service::Service>,
}

/// What the kernel process has of the host's driver: its folders, by the name the guest mounts
/// each by, its nodes, and the words for the guest's side of the part.
fn given(folders: Vec<(String, PathBuf)>, nodes: Vec<PathBuf>, words: Vec<String>) -> Given {
    let folders = (folders.into_iter())
        .map(|(name, folder)| ("--system-folder", format!("{name}={}", folder.display())));
    let nodes = (nodes.into_iter()).map(|node| ("--device", node.display().to_string()));
    Given {
        arguments: (folders.chain(nodes))
            .flat_map(|(option, value)| [option.to_owned(), value])
            .collect(),
        words,
        ..Given::default()
    }
}

impl Cuda {
    #[cfg(windows)]
    fn find(&mut self, state: &Path) -> Given {
        use dsl_host_cuda::service::{gpus, has_driver, Service};
        use dsx_process::contain::Container;
        if !has_driver() {
            return Given::default();
        }
        let libraries = std::env::current_exe()
            .map(|own| own.with_file_name("cuda"))
            .unwrap_or_default();
        if let Some(missing) = (driver::OWN.iter())
            .chain(&driver::INSTEAD)
            .chain([&driver::AUDIT])
            .chain(&driver::FOR_CONTAINERS)
            .chain([&driver::FOR_SERVICES])
            .find(|name| !libraries.join(name).is_file())
        {
            eprintln!(
                "dsl-hostd: programs of the guest have no CUDA: {} is not there",
                libraries.join(missing).display()
            );
            return Given::default();
        }
        let started = std::env::current_exe().and_then(|own| {
            let worker = own.with_file_name(format!("dsl-cuda{}", std::env::consts::EXE_SUFFIX));
            let container = Container::identity(&crate::container::name()?)?;
            Service::start(
                &Container::kernel_of(&container)?,
                &worker,
                &crate::cuda_packages::store(state),
            )
        });
        match started {
            Ok(service) => self.service = Some(service),
            Err(why) => {
                eprintln!("dsl-hostd: programs of the guest have no CUDA: {why}");
                return Given::default();
            }
        }
        let folders = vec![(driver::OWN_FOLDER.to_owned(), libraries)];
        given(folders, Vec::new(), vec![driver::gpus_word(gpus())])
    }

    #[cfg(target_os = "linux")]
    fn find(&mut self, _state: &Path) -> Given {
        let root = std::path::Path::new("/");
        let nodes = driver::nodes(root);
        match driver::find(root).filter(|_| !nodes.is_empty()) {
            Some(found) => given(found.named(), nodes, vec![found.word()]),
            None => Given::default(),
        }
    }
}

impl Part for Cuda {
    fn name(&self) -> &'static str {
        "cuda"
    }

    /// Without CUDA the guest starts all the same.
    fn prepare(&mut self, running: &Running<'_>) -> Result<Given, String> {
        Ok(self.find(running.state))
    }

    #[cfg(windows)]
    fn links(&self) -> Vec<(String, String)> {
        let service = self.service.iter();
        service
            .map(|service| {
                let name = dsl_host_cuda::service::LINK.to_owned();
                (name, service.place().to_owned())
            })
            .collect()
    }
}
