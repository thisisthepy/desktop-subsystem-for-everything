//! How a distribution starts the compositor, and how its apps find it.
//!
//! systemd listens for it: a user's displays are there from the start, and no program is behind them
//! until an app connects. The compositor serves one user, and ends with that user's last app. It starts as
//! root, for the host's devices, and becomes the user (`server/devices.linux.rs`). After a crash the next
//! app starts it, as after any other end.

/// Where a distribution finds the compositor.
const PROGRAM: &str = "/run/dsl/parts/compositor/dsl-compositor";

/// The link of the host's that is there when the host has a desktop to show windows on.
pub const HOST: &str = "/dev/host-dsl-windows";

/// The name of a user's Wayland display, in the folder of that user's sockets.
pub const WAYLAND: &str = "wayland-0";

/// Where the sockets of X displays are, each by its number.
pub const X11_FOLDER: &str = "/tmp/.X11-unix";

/// The X display of the user whose apps the host opens. It is another name of that user's own.
pub const MAIN_X11: &str = ":0";

/// The number of the X display of the user `uid`: past those that an X server takes for itself, and none
/// that is too large for a display.
pub fn x11_number(uid: u32) -> u32 {
    100 + uid % 65_000
}

pub fn compositor(uid: u32) -> String {
    format!("dsl-compositor-{uid}.service")
}

/// The names of the units that listen for the user `uid`.
pub fn sockets(uid: u32) -> [String; 2] {
    [
        format!("dsl-wayland-{uid}.socket"),
        format!("dsl-x11-{uid}.socket"),
    ]
}

/// The units of the user `uid`, whose sockets are in `folder`, by name. `is_main` says that the host opens
/// this user's apps. Without a desktop on the host nothing listens.
pub fn units(uid: u32, folder: &str, is_main: bool) -> [(String, String); 3] {
    let [wayland, x11] = sockets(uid);
    let service = compositor(uid);
    let number = x11_number(uid);
    let main = if is_main {
        format!("Symlinks={X11_FOLDER}/X0\n")
    } else {
        String::new()
    };
    // The X server lets in whoever reaches it, so the kernel lets nobody else than this user and root.
    let owner = if uid == 0 {
        String::new()
    } else {
        format!("SocketUser={uid}\n")
    };
    [
        (
            wayland,
            format!(
                "\
[Unit]
Description=Waits for the first Wayland app of user {uid}
ConditionPathExists={HOST}
[Socket]
ListenStream={folder}/{WAYLAND}
Service={service}
"
            ),
        ),
        (
            x11,
            format!(
                "\
[Unit]
Description=Waits for the first X11 app of user {uid}
ConditionPathExists={HOST}
[Socket]
ListenStream={X11_FOLDER}/X{number}
{main}{owner}SocketMode=0600
DirectoryMode=1777
Service={service}
"
            ),
        ),
        (
            service,
            format!(
                "\
[Unit]
Description=Shows the windows of apps on the host
Documentation=https://github.com/thisisthepy/desktop-subsystem-for-everything
StartLimitIntervalSec=0
[Service]
Type=notify
NotifyAccess=main
ExecStart={PROGRAM} {uid}
UMask=0077
Sockets={}
Environment=XDG_RUNTIME_DIR=/run/user/{uid} DISPLAY=:{number}
",
                sockets(uid).join(" ")
            ),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr4_systemd_listens_where_the_users_apps_look() {
        let [(_, wayland), (_, x11), (name, service)] = units(1000, "/run/dsl/users/1000", true);
        assert!(wayland.contains("ListenStream=/run/dsl/users/1000/wayland-0\n"));
        assert!(x11.contains("ListenStream=/tmp/.X11-unix/X1100\n"));
        assert!(x11.contains("Symlinks=/tmp/.X11-unix/X0\n"));
        for socket in [&wayland, &x11] {
            assert!(socket.contains(&format!("Service={name}\n")));
            assert!(socket.contains(&format!("ConditionPathExists={HOST}\n")));
        }
        for socket in sockets(1000) {
            assert!(service.contains(&socket));
        }
        // It becomes the user itself, once it has the devices that only root may open.
        assert!(service.contains("dsl-compositor 1000\n") && !service.contains("User="));
        assert!(service.contains("DISPLAY=:1100\n"));
    }

    #[test]
    fn l_fr4_only_the_user_and_root_reach_an_x_display() {
        for (uid, owner) in [(1000, true), (0, false)] {
            let [_, (_, x11), _] = units(uid, "/f", false);
            assert!(x11.contains("SocketMode=0600\n"));
            assert_eq!(x11.contains("SocketUser=1000\n"), owner);
            assert!(!x11.contains("Symlinks="));
        }
    }

    #[test]
    fn l_fr4_every_users_x_display_has_a_number_that_programs_take() {
        for uid in [0, 1000, 65_534, u32::MAX] {
            assert!((33..=65_535).contains(&x11_number(uid)));
        }
    }
}
