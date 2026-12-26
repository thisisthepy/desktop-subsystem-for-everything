//! The messages of `integration.proto`, and the first exchange on a connection that carries
//! them: two builds made from different definitions never exchange anything else.

use std::time::Duration;

use dsx_transport::{Connection, TransportError};
use prost::Message;

#[allow(clippy::all)]
mod generated {
    include!(concat!(env!("OUT_DIR"), "/dsl.integration.v1.rs"));
}
include!(concat!(env!("OUT_DIR"), "/schema.rs"));

pub mod shares;
pub mod terminals;

pub use envelope::Body;
pub use generated::*;

/// The name of the guest's device for its connection (`/dev/host-dsl-integration`).
pub const LINK: &str = "dsl-integration";

/// The name of the guest's device for the file servers of all distributions. The guest's first
/// program alone opens it, says in the first bytes whose server it is for (a byte with the length of
/// the id, and the id), and hands the connection to that distribution.
pub const FILES_LINK: &str = "dsl-files";

/// The first bytes of a connection of [`FILES_LINK`]: the files are those of `distribution`.
pub fn whose_files(distribution: &str) -> Vec<u8> {
    let length = u8::try_from(distribution.len()).unwrap_or(0);
    [&[length], &distribution.as_bytes()[..length.into()]].concat()
}

/// Reads what [`whose_files`] wrote.
pub fn read_whose_files(from: &mut dyn std::io::Read) -> std::io::Result<String> {
    let mut length = [0];
    from.read_exact(&mut length)?;
    let mut distribution = vec![0; length[0].into()];
    from.read_exact(&mut distribution)?;
    String::from_utf8(distribution).map_err(|_| std::io::ErrorKind::InvalidData.into())
}

/// The name of the guest's device that tells the host which app each sound is of.
pub const SOUND_LINK: &str = "dsl-sound";

/// The name the host knows an app by where only letters, digits, `_` and `.` are allowed: the
/// app's sound in the volume mixer, and the entry whose name and icon it is shown with. `app` is
/// an [`App::id`], with or without its ending, or what an app calls itself.
pub fn app_name(distribution: &str, app: &str) -> String {
    let app = app.strip_suffix(".desktop").unwrap_or(app);
    let plain = |text: &str, dot: char| -> String {
        text.chars()
            .map(|c| match c {
                c if c.is_ascii_alphanumeric() => c,
                '.' => dot,
                _ => '_',
            })
            .collect()
    };
    let mut name = format!("{}.{}", plain(distribution, '_'), plain(app, '.'));
    while name.contains("..") {
        name = name.replace("..", ".");
    }
    name.truncate(MAX_NAME);
    name
}

/// The most of [`app_name`]: an AppUserModelID has 128 characters, with a subsystem's name.
const MAX_NAME: usize = 110;

/// What the host's desktop knows an app by: the AppUserModelID of its windows and its shortcut on
/// Windows, and the name of its desktop entry on Linux, which its windows have too.
pub fn desktop_id(distribution: &str, app: &str) -> String {
    format!("{DESKTOP_PREFIX}{}", app_name(distribution, app))
}

/// What each [`desktop_id`] begins with.
pub const DESKTOP_PREFIX: &str = "dsl.";

/// How long the other end may take over the first exchange.
const HELLO: Duration = Duration::from_secs(10);

fn hello(build: &str) -> Hello {
    Hello {
        protocol_version: ProtocolVersion::Current as u32,
        schema_hash: SCHEMA_HASH.to_vec(),
        build: build.to_owned(),
    }
}

/// Sends one message.
pub fn send(connection: &mut dyn Connection, body: Body) -> Result<(), String> {
    connection
        .send(&encode(body))
        .map_err(|error| error.to_string())
}

/// One message as a frame.
pub fn encode(body: Body) -> Vec<u8> {
    Envelope { body: Some(body) }.encode_to_vec()
}

/// The message of a frame. `None` for one this build does not know.
pub fn decode(frame: &[u8]) -> Result<Option<Body>, String> {
    Envelope::decode(frame)
        .map(|envelope| envelope.body)
        .map_err(|error| format!("a message cannot be read: {error}"))
}

fn first(connection: &mut dyn Connection) -> Result<Option<Body>, NotGreeted> {
    let frame = connection.recv(Some(HELLO))?;
    decode(&frame).map_err(NotGreeted::Refused)
}

/// Why a connection carries nothing after the first exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotGreeted {
    /// The other end closed it before it answered: it took nothing.
    Closed,
    Refused(String),
}

impl From<TransportError> for NotGreeted {
    fn from(why: TransportError) -> NotGreeted {
        match why {
            TransportError::Closed => NotGreeted::Closed,
            why => NotGreeted::Refused(why.to_string()),
        }
    }
}

impl std::fmt::Display for NotGreeted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotGreeted::Closed => TransportError::Closed.fmt(f),
            NotGreeted::Refused(why) => f.write_str(why),
        }
    }
}

impl From<NotGreeted> for String {
    fn from(why: NotGreeted) -> String {
        why.to_string()
    }
}

/// The first exchange, for the end that connected.
pub fn greet(connection: &mut dyn Connection, build: &str) -> Result<(), NotGreeted> {
    connection.send(&encode(Body::Hello(hello(build))))?;
    let refused = match first(connection)? {
        Some(Body::HelloAnswer(answer)) if answer.refused.is_empty() => return Ok(()),
        Some(Body::HelloAnswer(answer)) => answer.refused,
        _ => "the other side did not answer the first message".to_owned(),
    };
    Err(NotGreeted::Refused(refused))
}

/// The first exchange, for the end that was connected to.
pub fn answer(connection: &mut dyn Connection, build: &str) -> Result<(), String> {
    let Some(Body::Hello(theirs)) = first(connection)? else {
        return Err("the first message is not the one that opens a connection".to_owned());
    };
    let ours = hello(build);
    let short = |hash: &[u8]| -> String {
        hash.iter()
            .take(4)
            .map(|byte| format!("{byte:02x}"))
            .collect()
    };
    let refused = if theirs.protocol_version != ours.protocol_version
        || theirs.schema_hash != ours.schema_hash
    {
        format!(
            "{} was built from a different definition (version {}, hash {}) than {build} \
             (version {}, hash {})",
            theirs.build,
            theirs.protocol_version,
            short(&theirs.schema_hash),
            ours.protocol_version,
            short(&ours.schema_hash),
        )
    } else {
        String::new()
    };
    send(
        connection,
        Body::HelloAnswer(HelloAnswer {
            refused: refused.clone(),
        }),
    )?;
    if refused.is_empty() {
        Ok(())
    } else {
        Err(refused)
    }
}

/// The text of `texts` for a user of `language` (`ko`, `pt-BR`, `zh-Hant`), as the desktop entry
/// specification matches languages: the language with its country, the language alone, then the
/// text for every other.
pub fn localized<'a>(texts: &'a [Localized], language: &str) -> &'a str {
    let language = language.replace('-', "_");
    // The specification names countries where a host names the script.
    let wanted = match language.as_str() {
        "zh_Hans" => "zh_CN",
        "zh_Hant" => "zh_TW",
        other => other,
    };
    let alone = wanted.split(['_', '@']).next().unwrap_or(wanted);
    [wanted, alone, ""]
        .iter()
        .find_map(|key| texts.iter().find(|text| text.language == **key))
        .or(texts.first())
        .map_or("", |text| text.text.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsx_transport::memory::connection_pair;

    #[test]
    fn pr2_two_builds_of_one_definition_connect() {
        let (mut guest, mut host) = connection_pair();
        let answered = std::thread::spawn(move || answer(&mut host, "host"));
        greet(&mut guest, "guest").unwrap();
        answered.join().unwrap().unwrap();
    }

    #[test]
    fn pr2_a_build_of_another_definition_is_refused() {
        let (mut guest, mut host) = connection_pair();
        let other = Hello {
            schema_hash: vec![0; 32],
            ..hello("old guest")
        };
        send(&mut guest, Body::Hello(other)).unwrap();
        assert!(answer(&mut host, "host").unwrap_err().contains("00000000"));
        let Some(Body::HelloAnswer(told)) = first(&mut guest).unwrap() else {
            panic!("no answer");
        };
        assert!(told.refused.contains("old guest"));
    }

    #[test]
    fn lfr5_an_app_has_one_name_in_each_distribution() {
        assert_eq!(
            app_name("ubuntu-26.04", "org.gnome.Text-Editor.desktop"),
            "ubuntu_26_04.org.gnome.Text_Editor"
        );
        assert_eq!(app_name("a", "firefox"), app_name("a", "firefox.desktop"));
        assert_ne!(app_name("a", "firefox"), app_name("b", "firefox"));
        assert_eq!(app_name("a", "../x"), "a._x");
        assert_eq!(app_name("a", &"x".repeat(300)).len(), 110);
    }

    #[test]
    fn lfr5_a_name_is_the_one_of_the_users_language() {
        let text = |language: &str, text: &str| Localized {
            language: language.into(),
            text: text.into(),
        };
        let names = [
            text("", "Files"),
            text("ko", "파일"),
            text("pt", "Ficheiros"),
            text("pt_BR", "Arquivos"),
            text("zh_TW", "檔案"),
        ];
        for (language, name) in [
            ("ko", "파일"),
            ("ko-KR", "파일"),
            ("pt-BR", "Arquivos"),
            ("pt-PT", "Ficheiros"),
            ("zh-Hant", "檔案"),
            ("zh-Hans", "Files"),
            ("de", "Files"),
        ] {
            assert_eq!(localized(&names, language), name, "{language}");
        }
        assert_eq!(localized(&[], "ko"), "");
    }
}
