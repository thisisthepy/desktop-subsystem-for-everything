//! The distributions as names of SSH's (`ubuntu-26.04.dsl`), for editors and IDEs that know SSH and not
//! DSL: VS Code's Remote-SSH, JetBrains Gateway.
//!
//! No server waits and no port is opened. SSH's client starts `dsl ssh <id>` for each connection
//! (`ProxyCommand`), which runs the distribution's own `sshd -i` over its standard streams as the default
//! user, and ends with it. So a connection may do what `dsl shell` may, with the same user, and nobody else
//! reaches it. SSH wants both sides to have keys all the same. The host's is made here once and is of use
//! nowhere else, and the distribution's is in the memory of one that runs.
//!
//! The names are in a file of DSL's own ([`FILE`]), and one line at the top of the user's `~/.ssh/config`
//! has SSH read it. Nothing else there is DSL's, and the line goes with the last distribution or with DSL.
//! They are looked at when the terminal's profiles are, and when a distribution has another default user.

use std::io;
use std::path::{Path, PathBuf};

use dsl_base_protocol::settings::ssh_name;
use dsx_files::file_write::replace_if_changed;
use dsx_files::lock::Lock;
use ed25519_dalek::SigningKey;

use crate::{first_user, install, own_settings};

/// The folder of all that is here, in that of DSL's state.
const FOLDER: &str = "ssh";
/// The names, as SSH's client reads them.
const FILE: &str = "config";
/// The key of the host's side, and what the distribution's side knows it by.
const KEY: &str = "key";
const PUBLIC: &str = "key.pub";
/// The user's file as it was before DSL last changed it.
const BEFORE: &str = "config-before";

/// SSH's own file of the user's, in their home.
pub const USERS: &str = ".ssh/config";

/// The mark that a text file may begin with.
const MARK: &[u8] = b"\xef\xbb\xbf";

/// Has SSH know the distributions of `state` and no others. Another state than the user's own, as a test
/// has, is nothing the user's SSH knows.
pub fn follow(state: &Path) -> Result<(), String> {
    if crate::places::state().is_none_or(|own| own != state) {
        return Ok(());
    }
    let own = std::env::current_exe().map_err(|why| why.to_string())?;
    let dsl = own.with_file_name(format!("dsl{}", std::env::consts::EXE_SUFFIX));
    let ids = install::read_installed(state).ids().to_vec();
    follow_in(state, &home()?, &dsl, &ids).map_err(|why| format!("the names for SSH: {why}"))
}

/// [`follow`] for a list that was just read, which says of what goes wrong instead of ending with it: the
/// distributions are there without their names.
pub fn follow_or_say(state: &Path) {
    if let Err(why) = follow(state) {
        eprintln!("dsl: {why}");
    }
}

/// Takes all of it away.
pub fn clear(state: &Path) -> Result<(), String> {
    if crate::places::state().is_none_or(|own| own != state) {
        return Ok(());
    }
    follow_in(state, &home()?, Path::new(""), &[])
        .map_err(|why| format!("the names for SSH: {why}"))
}

#[cfg(windows)]
fn home() -> Result<PathBuf, String> {
    use dsx_base::user_folders::{own_folder, UserFolder};
    own_folder(UserFolder::Profile)
}

#[cfg(not(windows))]
fn home() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").filter(|home| !home.is_empty());
    home.map(PathBuf::from)
        .ok_or_else(|| "the user has no home folder".to_owned())
}

/// [`follow`] for the user whose home is `home`, with the names leading to the program `dsl`.
pub fn follow_in(state: &Path, home: &Path, dsl: &Path, ids: &[String]) -> Result<(), String> {
    let at = |path: &Path, why: io::Error| format!("{}: {why}", path.display());
    let folder = state.join(FOLDER);
    let users = home.join(USERS);
    if ids.is_empty() && !folder.is_dir() {
        return Ok(());
    }
    if !folder.is_dir() {
        dsx_base::own_folder::make(&folder).map_err(|why| at(&folder, why))?;
    }
    let lock = folder.join("lock");
    let alone = Lock::wait(&lock).map_err(|why| at(&lock, why))?;
    let line = include(&names(state));
    if ids.is_empty() {
        change(&users, &folder, |text| without(text, &line)).map_err(|why| at(&users, why))?;
        drop(alone);
        return std::fs::remove_dir_all(&folder).map_err(|why| at(&folder, why));
    }
    let key = folder.join(KEY);
    if !key.exists() {
        let made = new_key().map_err(|why| at(&key, why))?;
        // The key last: with it the other is there too.
        std::fs::write(folder.join(PUBLIC), public_text(&made)).map_err(|why| at(&folder, why))?;
        write_key(&key, private_text(&made).as_bytes()).map_err(|why| at(&key, why))?;
    }
    let told = crate::places::state()
        .is_none_or(|own| own != state)
        .then_some(state);
    let named = |id: &String| {
        // Nobody is named before the first opening asked who it is, and `dsl ssh` says so.
        let user =
            (!first_user::is_needed(state, id)).then(|| own_settings::default_user(state, id));
        entry(id, user.as_deref(), dsl, told, &key)
    };
    let text: String = ids.iter().map(named).collect();
    let text =
        format!("# DSL writes this file, and writes it again when a distribution changes.\n{text}");
    let file = folder.join(FILE);
    replace_if_changed(&file, text.as_bytes(), "new").map_err(|why| at(&file, why))?;
    // Once there is what it leads to.
    change(&users, &folder, |text| with(text, &line)).map_err(|why| at(&users, why))
}

/// A path as SSH's file has it: a `%` begins something else there, and a `\` is one in Windows alone.
fn quoted(path: &Path) -> String {
    let path = path.to_string_lossy();
    let path = if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.into_owned()
    };
    format!("\"{path}\"")
}

/// The file with the names, in the folder `state` of DSL's.
pub fn names(state: &Path) -> PathBuf {
    state.join(FOLDER).join(FILE)
}

/// The line that has SSH read `file`.
pub fn include(file: &Path) -> String {
    format!("Include {}", quoted(file))
}

/// What SSH is told of the distribution `id`. The program is told of `state` when it is not the user's own.
fn entry(id: &str, user: Option<&str>, dsl: &Path, state: Option<&Path>, key: &Path) -> String {
    let name = ssh_name(id);
    // Some tools write a name in small letters.
    let small = name.to_ascii_lowercase();
    let names = if small == name {
        name
    } else {
        format!("{name} {small}")
    };
    let user = user
        .map(|user| format!("    User {user}\n"))
        .unwrap_or_default();
    // The host's shell runs this one, which knows its own way of writing a path.
    let program = dsl.to_string_lossy().replace('%', "%%");
    let told = match state {
        Some(state) => format!(" --state {}", quoted(state).replace('%', "%%")),
        None => String::new(),
    };
    let key = quoted(key).replace('%', "%%");
    format!(
        "\nHost {names}\n{user}\
         \x20   ProxyCommand \"{program}\"{told} ssh {id}\n\
         \x20   IdentityFile {key}\n\
         \x20   IdentitiesOnly yes\n\
         \x20   PreferredAuthentications publickey\n\
         \x20   # `dsl` leads to the distribution itself, whose key is another at each of its starts.\n\
         \x20   StrictHostKeyChecking no\n\
         \x20   UserKnownHostsFile /dev/null\n\
         \x20   GlobalKnownHostsFile /dev/null\n\
         \x20   LogLevel ERROR\n"
    )
}

/// `text` with `line` before all else. SSH takes a line further down for a part of the host above it.
fn with(text: &[u8], line: &str) -> Vec<u8> {
    if has(text, line) {
        return text.to_vec();
    }
    let rest = text.strip_prefix(MARK).unwrap_or(text);
    let mark = &text[..text.len() - rest.len()];
    let end: &[u8] = if rest.windows(2).any(|two| two == b"\r\n") {
        b"\r\n"
    } else {
        b"\n"
    };
    [mark, line.as_bytes(), end, rest].concat()
}

/// `text` without `line`, wherever the user has it now.
pub fn without(text: &[u8], line: &str) -> Vec<u8> {
    let rest = text.strip_prefix(MARK).unwrap_or(text);
    let mark = &text[..text.len() - rest.len()];
    let left = rest
        .split_inclusive(|byte| *byte == b'\n')
        .filter(|one| !is(one, line));
    std::iter::once(mark)
        .chain(left)
        .collect::<Vec<_>>()
        .concat()
}

fn has(text: &[u8], line: &str) -> bool {
    let rest = text.strip_prefix(MARK).unwrap_or(text);
    rest.split(|byte| *byte == b'\n').any(|one| is(one, line))
}

fn is(one: &[u8], line: &str) -> bool {
    one.trim_ascii() == line.as_bytes()
}

/// Has the user's file `users` be what `changed` makes of it. It is written where it is, so a link stays
/// one and who may read it stays the same, and `folder` has what it was until then. A file that DSL's line
/// was all of was not there before. What a link leads to is not DSL's to make or to remove.
fn change(users: &Path, folder: &Path, changed: impl FnOnce(&[u8]) -> Vec<u8>) -> io::Result<()> {
    let is_link = std::fs::symlink_metadata(users).is_ok_and(|known| known.is_symlink());
    let before = match std::fs::read(users) {
        Err(why) if why.kind() == io::ErrorKind::NotFound && !is_link => None,
        read => Some(read?),
    };
    let after = changed(before.as_deref().unwrap_or_default());
    match before {
        Some(before) if before == after => return Ok(()),
        Some(_) if after.is_empty() && !is_link => return std::fs::remove_file(users),
        Some(before) => std::fs::write(folder.join(BEFORE), before)?,
        None if after.is_empty() => return Ok(()),
        None => {
            if let Some(own) = users.parent().filter(|own| !own.is_dir()) {
                dsx_base::own_folder::make(own)?;
            }
        }
    }
    std::fs::write(users, after)
}

fn new_key() -> io::Result<SigningKey> {
    let mut seed = [0; 32];
    getrandom::getrandom(&mut seed).map_err(|why| io::Error::other(why.to_string()))?;
    Ok(SigningKey::from_bytes(&seed))
}

/// SSH's client takes no key that others may read. On Windows the folder of the state is the user's alone.
fn write_key(path: &Path, text: &[u8]) -> io::Result<()> {
    let mut file = std::fs::File::options();
    file.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
    let partial = path.with_extension("new");
    let _ = std::fs::remove_file(&partial);
    io::Write::write_all(&mut file.open(&partial)?, text)?;
    std::fs::rename(partial, path)
}

/// The kind of these keys.
const KIND: &[u8] = b"ssh-ed25519";

/// `parts`, each behind its length, as SSH writes them.
fn joined(parts: &[&[u8]]) -> Vec<u8> {
    let one = |part: &&[u8]| [&(part.len() as u32).to_be_bytes()[..], part].concat();
    parts.iter().flat_map(one).collect()
}

fn base64(bytes: &[u8]) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for three in bytes.chunks(3) {
        let all = (0..3).fold(0, |all, at| {
            all << 8 | u32::from(*three.get(at).unwrap_or(&0))
        });
        for at in 0..4 {
            text.push(match at <= three.len() {
                true => LETTERS[(all >> (18 - 6 * at) & 63) as usize] as char,
                false => '=',
            });
        }
    }
    text
}

/// The key as the line of the other side's list.
fn public_text(key: &SigningKey) -> String {
    let public = joined(&[KIND, key.verifying_key().as_bytes()]);
    format!("ssh-ed25519 {}", base64(&public))
}

/// The key as the file that `ssh-keygen` writes: OpenSSH's own form, with no words to open it by.
fn private_text(key: &SigningKey) -> String {
    let public = joined(&[KIND, key.verifying_key().as_bytes()]);
    let both = key.to_keypair_bytes();
    // Two numbers that are the same, by which one that is opened with wrong words is known.
    let mut private = [
        &[0; 8],
        &joined(&[KIND, key.verifying_key().as_bytes(), &both, b"DSL"])[..],
    ]
    .concat();
    let fill = private.len().next_multiple_of(8) - private.len();
    private.extend((1..=fill).map(|byte| byte as u8));
    let whole = [
        b"openssh-key-v1\0",
        &joined(&[b"none", b"none", b""])[..],
        &1u32.to_be_bytes(),
        &joined(&[&public, &private]),
    ]
    .concat();
    let text = base64(&whole);
    let lines: Vec<&str> = (0..text.len())
        .step_by(70)
        .map(|at| &text[at..text.len().min(at + 70)])
        .collect();
    format!(
        "-----BEGIN OPENSSH PRIVATE KEY-----\n{}\n-----END OPENSSH PRIVATE KEY-----\n",
        lines.join("\n")
    )
}

/// What the default user of a distribution runs for one connection, for whoever has the key of `state`. The
/// distribution's own files for its server are not read: that one is for others and may not even be on.
///
/// The user's own shell hands it to `sh`, so it has no single quote in it, nor two backslashes. What a
/// session starts with is what this one was given: the server gives its sessions nothing of its own.
pub fn server(state: &Path) -> Result<String, String> {
    let path = state.join(FOLDER).join(PUBLIC);
    let public =
        std::fs::read_to_string(&path).map_err(|why| format!("{}: {why}", path.display()))?;
    // Only what this file wrote goes into a line of the shell's.
    let is_plain = |c: char| c.is_ascii_alphanumeric() || " +/=-".contains(c);
    if public.is_empty() || !public.chars().all(is_plain) {
        return Err(format!("{} is no key", path.display()));
    }
    let script = format!(
        r#"mask=$(umask)
umask 077
sshd=/usr/sbin/sshd
if ! [ -x $sshd ]; then
    echo "dsl: this distribution has no SSH server: install openssh-server in it" >&2
    exit 127
fi
own=${{XDG_RUNTIME_DIR:-$HOME/.cache}}/dsl-ssh
mkdir -p "$own" || exit 1
[ "$(id -u)" != 0 ] || mkdir -p -m 755 /run/sshd
if ! [ -s "$own/host" ]; then
    ssh-keygen -q -t ed25519 -N "" -f "$own/host.$$" >&2 && mv -f "$own/host.$$" "$own/host" || exit 1
    rm -f "$own/host.$$.pub"
fi
echo "{public}" > "$own/key.$$" && mv -f "$own/key.$$" "$own/key" || exit 1
given=
for name in PATH LANG XDG_RUNTIME_DIR WAYLAND_DISPLAY DISPLAY XDG_SESSION_TYPE LIBGL_KOPPER_DRI2 DBUS_SESSION_BUS_ADDRESS LD_AUDIT BROWSER http_proxy https_proxy no_proxy; do
    value=$(printenv $name) && given="$given \"$name=$value\""
done
cat > "$own/config.$$" <<END
HostKey $own/host
AuthorizedKeysFile $own/key
AuthenticationMethods publickey
PermitRootLogin prohibit-password
StrictModes no
UsePAM no
PidFile none
PrintMotd no
PrintLastLog no
Subsystem sftp internal-sftp
SetEnv$given
END
mv -f "$own/config.$$" "$own/config" || exit 1
umask $mask
exec $sshd -i -f "$own/config""#
    );
    Ok(format!("exec /bin/sh -c '{script}'"))
}

#[cfg(test)]
#[path = "ssh_tests.rs"]
mod tests;
