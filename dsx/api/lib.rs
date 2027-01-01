//! The shared core's local API layer: what a subsystem's programs ask its service, what a
//! user chose in the settings, and what the computer installs next.
//!
//! - [`answers`]: the requests a service took and did not answer yet, which it answers before it ends.
//! - [`client`]: the client end of the local API, through which a subsystem's programs reach
//!   its service.
//! - [`dispatch`]: the service end of the local API, whatever the guest: the dispatch of
//!   every request any guest's clients make, and the part of a guest's own kind that answers
//!   the rest.
//! - [`client_requests`]: the client's requests that every guest answers alike: its tasks
//!   and apps, its apps' window settings, drags, widgets and the settings.
//! - [`status`]: what the caller's guest is doing and where an update of the subsystem
//!   stands, the requests that start and stop the guest, and the watch that follows it.
//! - [`follow_status`]: a follower's watch of the status, kept up as long as the follower
//!   runs.
//! - [`guest_ports`]: the guest's TCP ports the host's programs reach at the host's localhost,
//!   as the user chose.
//! - [`notices`]: the notices of a service that runs in no session of the user's, shown by the program that keeps
//!   the guest's windows there.
//! - [`org_policy`]: the policy an organization sets on the computers it manages, which wins
//!   over what a user chooses: what each value decides, once for every host.
//! - [`service`]: what the service end shares whatever its guest: the streams it carries with
//!   a client, the answers every guest's clients get alike, and the settings and facts it
//!   reports.
//! - [`serving`]: taking the service's clients, and the conversation with each up to its request
//!   and after the answer, whatever the service answers.
//! - [`settings`]: the settings store: the settings every guest has, the keys and sections a
//!   guest adds of its own, kept as the store finds them without knowing what they hold.
//! - [`tasks`]: a guest's tasks and apps as the local API carries them, whatever the guest
//!   knows of its apps.
//! - [`update`]: the signed lists every update reads, checked before anything in them is
//!   used, and the program list that names the subsystem's newest release.
//! - [`web`]: what an address on the web holds, read the way the host says and checked as the
//!   host checks who answers.
//!
//! This layer names no guest and no subsystem. What a guest has of its own (the list of its
//! images, the words its messages say) stays in that subsystem, which builds on what is here.

pub mod answers;
pub mod client;
pub mod client_requests;
pub mod dispatch;
pub mod follow_status;
pub mod guest_ports;
pub mod notices;
pub mod org_policy;
pub mod screenshots;
pub mod service;
pub mod serving;
pub mod settings;
pub mod status;
pub mod tasks;
pub mod update;
pub mod web;
