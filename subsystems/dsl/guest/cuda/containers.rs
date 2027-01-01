//! How a container of a distribution gets the GPU: a description of it by the Container Device Interface,
//! which Docker, Podman, containerd and NVIDIA's own Container Toolkit read.
//!
//! The description says what there is, as it is: the device, the files a program needs, and where they are.
//! With it `docker run --device nvidia.com/gpu=all` works as it stands. `docker run --gpus all` is Docker's
//! short way of saying the same, which it only knows where NVIDIA's Container Toolkit is installed, here as in
//! WSL. The toolkit has a service that describes the drivers it knows, those of Linux and of WSL; here it
//! finds neither and leaves the description to who made it.
//!
//! The file is in the folder for descriptions that last as long as the system runs, which comes before the
//! one that a user writes to. Docker reads it when it is asked for the device.

use crate::driver;
use std::path::Path;

pub const DESCRIPTION: &str = "/run/cdi/dsl-cuda.json";
/// The kind everyone knows NVIDIA's GPUs by.
const KIND: &str = "nvidia.com/gpu";
/// The oldest version with all that is used here.
const VERSION: &str = "0.5.0";
/// Where a program of a container sees which GPUs it was given, when that is not all of them
/// (`link/src/chosen.rs`).
const GIVEN: &str = "/run/dsl/gpus";
/// What a loader takes before every other library, whatever a program's variables are.
const PRELOADED: &str = "/etc/ld.so.preload";

/// What a container is given: the edits of the description.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
struct Edits {
    variables: Vec<String>,
    nodes: Vec<String>,
    /// Files and folders of the distribution, and where the container has them.
    mounts: Vec<(String, String)>,
}

fn text(text: &str) -> String {
    let mut all = String::from("\"");
    for one in text.chars() {
        match one {
            '"' | '\\' => all.extend(['\\', one]),
            one if (one as u32) < 0x20 => all.push_str(&format!("\\u{:04x}", one as u32)),
            one => all.push(one),
        }
    }
    all + "\""
}

impl Edits {
    fn json(&self) -> String {
        let mut parts = Vec::new();
        let mut part = |name: &str, all: Vec<String>| {
            if !all.is_empty() {
                parts.push(format!("\"{name}\": [\n    {}\n  ]", all.join(",\n    ")));
            }
        };
        part("env", self.variables.iter().map(|one| text(one)).collect());
        // Any user of the container may use it, as in the distribution.
        let node = |path: &String| format!("{{\"path\": {}, \"fileMode\": 438}}", text(path));
        part("deviceNodes", self.nodes.iter().map(node).collect());
        let mount = |(from, to): &(String, String)| {
            format!(
                "{{\"hostPath\": {}, \"containerPath\": {}, \
                 \"options\": [\"ro\", \"nosuid\", \"nodev\", \"bind\"]}}",
                text(from),
                text(to)
            )
        };
        part("mounts", self.mounts.iter().map(mount).collect());
        format!("{{{}}}", parts.join(", "))
    }
}

/// The description of `devices`, each with a name and what is its alone, and of what each of them needs.
fn description(devices: &[(String, Edits)], all: &Edits) -> String {
    let devices: Vec<String> = devices
        .iter()
        .map(|(name, edits)| {
            let (name, edits) = (text(name), edits.json());
            format!("{{\"name\": {name}, \"containerEdits\": {edits}}}")
        })
        .collect();
    format!(
        "{{\n\"cdiVersion\": \"{VERSION}\",\n\"kind\": \"{KIND}\",\n\"devices\": [\n  {}\n],\n\
         \"containerEdits\": {}\n}}\n",
        devices.join(",\n  "),
        all.json()
    )
}

/// The GPUs of a Windows host, which has `count` of them. `instead` says whether a program with a CUDA
/// runtime of its own gets this subsystem's.
pub fn own(count: u32, instead: bool) -> String {
    let there = format!("{}/{}", super::THERE, driver::OWN_FOLDER);
    let same = |path: &str| (path.to_owned(), path.to_owned());
    let mut all = Edits {
        // To a runtime of NVIDIA's toolkit it says that nothing is left for it to add.
        variables: vec!["NVIDIA_VISIBLE_DEVICES=void".to_owned()],
        nodes: vec![super::SERVICE.to_owned()],
        mounts: vec![same(&there), same(super::FIRST)],
    };
    // The names a loader looks for by itself, and what is started to see the GPU.
    let folder = format!("/usr/lib/{}", super::TRIPLET);
    let [cuda, management] = driver::OWN;
    for (name, file) in [(cuda, cuda), ("libcuda.so", cuda), (management, management)] {
        let mount = (format!("{there}/{file}"), format!("{folder}/{name}"));
        all.mounts.push(mount);
    }
    let manager = format!("/usr/bin/{}", driver::MANAGER);
    let ours = driver::FOR_CONTAINERS[1];
    all.mounts.push((format!("{there}/{ours}"), manager));
    if instead {
        let variable = format!("{}={}", super::VARIABLE, super::AUDIT);
        all.variables.push(variable);
        all.mounts.push(same(super::INSTEAD_FOLDER));
        let preloaded = super::PRELOADED.to_owned();
        all.mounts.push((preloaded, PRELOADED.to_owned()));
    }
    let mut devices = vec![("all".to_owned(), Edits::default())];
    for at in 0..count {
        let mut edits = Edits::default();
        if count > 1 {
            let mark = (super::FIRST.to_owned(), format!("{GIVEN}/{at}"));
            edits.mounts.push(mark);
        }
        devices.push((at.to_string(), edits));
    }
    description(&devices, &all)
}

/// The GPUs of a Linux host, by the nodes of its driver, with the driver's files where `links` has them for
/// the distribution.
pub fn theirs(nodes: &[String], links: &[(String, String)]) -> String {
    let number = |node: &String| {
        let number = node.strip_prefix("/dev/nvidia")?;
        number.parse::<u32>().ok()
    };
    let one = |nodes: Vec<String>| Edits {
        nodes,
        ..Edits::default()
    };
    let (gpus, others): (Vec<String>, Vec<String>) = nodes
        .iter()
        .cloned()
        .partition(|node| number(node).is_some());
    let mut devices = vec![("all".to_owned(), one(gpus.clone()))];
    devices.extend(gpus.iter().filter_map(|node| {
        let name = number(node)?.to_string();
        Some((name, one(vec![node.clone()])))
    }));
    let mounts = links
        .iter()
        .map(|(path, file)| (file.clone(), path.clone()));
    let all = Edits {
        variables: vec!["NVIDIA_VISIBLE_DEVICES=void".to_owned()],
        nodes: others,
        mounts: mounts.collect(),
    };
    description(&devices, &all)
}

/// The nodes of the host's driver that the guest has.
pub fn nodes() -> Vec<String> {
    let nodes = driver::nodes(Path::new("/")).into_iter();
    nodes.map(|node| node.display().to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How deep the brackets of `json` go, when each is closed by its own.
    fn whole(json: &str) -> bool {
        let mut open = Vec::new();
        let (mut in_text, mut skip) = (false, false);
        for one in json.chars() {
            match one {
                _ if skip => skip = false,
                '\\' if in_text => skip = true,
                '"' => in_text = !in_text,
                _ if in_text => {}
                '{' | '[' => open.push(one),
                '}' if open.pop() != Some('{') => return false,
                ']' if open.pop() != Some('[') => return false,
                _ => {}
            }
        }
        open.is_empty() && !in_text
    }

    #[test]
    fn lfr8_a_container_gets_the_device_and_the_files_a_program_needs() {
        let said = own(1, true);
        assert!(whole(&said), "{said}");
        for part in [
            "\"kind\": \"nvidia.com/gpu\"",
            "{\"name\": \"all\", \"containerEdits\": {}}",
            "{\"name\": \"0\", \"containerEdits\": {}}",
            "{\"path\": \"/dev/host-cuda\", \"fileMode\": 438}",
            "\"LD_AUDIT=/usr/lib/dsl-cuda/audit.so\"",
            "\"hostPath\": \"/usr/lib/dsl-cuda/container.preload\", \
             \"containerPath\": \"/etc/ld.so.preload\"",
            "\"hostPath\": \"/run/dsl/parts/cuda/cuda-libraries/dsl-gpu\", \
             \"containerPath\": \"/usr/bin/nvidia-smi\"",
            "/libcuda.so.1\", \"options\"",
        ] {
            assert!(said.contains(part), "{part}: {said}");
        }
        // Nothing by which a container could start a program of the host.
        assert!(
            !said.contains(&format!("host-{}", dsl_run_protocol::LINK)),
            "{said}"
        );
    }

    #[test]
    fn lfr8_a_container_gets_only_the_gpus_it_is_given() {
        let said = own(2, true);
        assert!(whole(&said), "{said}");
        for at in 0..2 {
            let mark = format!("\"containerPath\": \"/run/dsl/gpus/{at}\"");
            assert_eq!(said.matches(&mark).count(), 1, "{said}");
        }
        assert!(!said.contains("\"name\": \"2\""));
        let link = include_str!("link/src/chosen.rs");
        assert!(link.contains(&format!("FOLDER: &str = \"{GIVEN}\"")));
        // A host that does not say how many it has, has them all.
        assert_eq!(own(0, true).matches("\"name\"").count(), 1);
    }

    #[test]
    fn lfr8_a_container_has_its_own_runtime_when_that_is_turned_off() {
        let said = own(1, false);
        assert!(whole(&said), "{said}");
        for not in ["LD_AUDIT", "preload", super::super::INSTEAD_FOLDER] {
            assert!(!said.contains(not), "{said}");
        }
        assert!(said.contains("libcuda.so.1"));
    }

    #[test]
    fn lfr8_a_container_on_a_linux_host_gets_the_nodes_of_the_gpus_it_is_given() {
        let nodes = ["/dev/nvidia0", "/dev/nvidia1", "/dev/nvidiactl"].map(str::to_owned);
        let links = [("/usr/lib/x/libcuda.so.1", "/run/dsl/parts/cuda/nvidia-0/l")];
        let links = links.map(|(path, file)| (path.to_owned(), file.to_owned()));
        let said = theirs(&nodes, &links);
        assert!(whole(&said), "{said}");
        // Once with all of them, and once by itself.
        assert_eq!(said.matches("\"/dev/nvidia1\"").count(), 2, "{said}");
        assert_eq!(said.matches("\"/dev/nvidiactl\"").count(), 1, "{said}");
        assert_eq!(said.matches("\"name\"").count(), 3, "{said}");
        let mount = "{\"hostPath\": \"/run/dsl/parts/cuda/nvidia-0/l\", \
                     \"containerPath\": \"/usr/lib/x/libcuda.so.1\"";
        assert!(said.contains(mount), "{said}");
    }

    #[test]
    fn lfr8_a_name_with_any_sign_in_it_stays_one_text() {
        assert_eq!(text("a\"b\\c\n"), "\"a\\\"b\\\\c\\u000a\"");
    }
}
