//! The names, version information and icon a program carries, as resources of Windows.
//!
//! The desktop names a program by its version information (`FileDescription`) and shows the
//! first icon group in it. Task Manager and the taskbar take both from the executable, so every
//! program of a subsystem carries them, under names of the subsystem's own ([`Product`]).
//!
//! The bytes are built here in plain Rust, so the build scripts need no resource compiler:
//! [`Product::embed`] writes a `.res` file the linker takes as it is. [`mui`] makes the files that
//! give one program another name and icon at each of its names on disk.

use std::path::Path;

pub mod mui;

pub mod languages {
    //! The fourteen languages the subsystems are translated into, in the order every
    //! translated table lists them (English first), and the Windows language IDs each is
    //! written under.

    /// How many languages there are.
    pub const COUNT: usize = 14;

    /// Each language's tag: `en`, `ko`, `ja`, `zh-CN`, `zh-TW`, `es`, `fr`, `de`, `pt-BR`,
    /// `ru`, `it`, `vi`, `id`, `tr`.
    pub const TAGS: [&str; COUNT] = [
        "en", "ko", "ja", "zh-CN", "zh-TW", "es", "fr", "de", "pt-BR", "ru", "it", "vi", "id", "tr",
    ];

    /// The Windows language IDs (LANGIDs) each language's resources are written under, so
    /// Windows' resource loader finds them for a user of any of them: the language's own ID
    /// first, then the regions that read the same translation, then the language's neutral
    /// ID, which the loader tries for a region not listed. Hong Kong (0x0C04) and Macao
    /// (0x1404) read Traditional Chinese with Taiwan; Singapore (0x1004) reads Simplified
    /// Chinese with China; Portugal (0x0816) reads Brazilian Portuguese.
    pub const LANGIDS: [&[u16]; COUNT] = [
        &[0x0409, 0x0809, 0x0009],
        &[0x0412, 0x0012],
        &[0x0411, 0x0011],
        &[0x0804, 0x1004, 0x0004],
        &[0x0404, 0x0C04, 0x1404, 0x7C04],
        &[0x0C0A, 0x080A, 0x000A],
        &[0x040C, 0x000C],
        &[0x0407, 0x0007],
        &[0x0416, 0x0816, 0x0016],
        &[0x0419, 0x0019],
        &[0x0410, 0x0010],
        &[0x042A, 0x002A],
        &[0x0421, 0x0021],
        &[0x041F, 0x001F],
    ];

    /// The position of the language tagged `tag` in [`TAGS`].
    pub fn index(tag: &str) -> Option<usize> {
        TAGS.iter().position(|t| *t == tag)
    }
}

/// English (United States), the language of every program's main version information.
pub const LANG_EN_US: u16 = 0x0409;
/// The code page the strings are in: Unicode.
pub const CODE_PAGE_UNICODE: u16 = 1200;

/// What type a resource is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Number(u16),
    Name(&'static str),
}

/// `RT_ICON`: one image of an icon.
pub const RT_ICON: Kind = Kind::Number(3);
/// `RT_GROUP_ICON`: the list of an icon's images.
pub const RT_GROUP_ICON: Kind = Kind::Number(14);
/// `RT_STRING`: a block of sixteen strings of a string table.
pub const RT_STRING: Kind = Kind::Number(6);
/// `RT_VERSION`: the version information.
pub const RT_VERSION: Kind = Kind::Number(16);
/// `RT_RCDATA`: raw data the program reads itself.
pub const RT_RCDATA: Kind = Kind::Number(10);

/// The types of the resources an app has of its own beside its name for a program that every app has a
/// further name of ([`mui`]): its icon and its name.
pub const PROCESS_BY_APP: [u16; 3] = [3, 14, 16];
/// Those the program shows itself where there are none.
pub const PROCESS_KEPT: [u16; 3] = [3, 14, 16];

/// The largest image an icon resource holds, in pixels on a side.
pub const MAX_ICON_IMAGE_SIDE: u32 = 256;

/// The ID of the icon group every program shows, the first in its file.
pub const ICON_GROUP_ID: u16 = 1;
/// The ID of the version information.
pub const VERSION_ID: u16 = 1;
/// The strings of one language's version information.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionStrings {
    /// The name Task Manager and the taskbar show.
    pub description: String,
    pub product: String,
    pub company: String,
    /// The file's own name without `.exe`.
    pub internal_name: String,
    /// The release, such as `0.1.8`.
    pub version: String,
}

/// A release number such as `0.1.8` as the four 16-bit parts version information holds.
/// Parts that are missing or not numbers are zero.
pub fn version_parts(version: &str) -> [u16; 4] {
    let mut parts = [0u16; 4];
    let numbers = version
        .split(['.', '-', '+'])
        .map(|part| part.parse::<u16>().unwrap_or(0));
    for (slot, number) in parts.iter_mut().zip(numbers) {
        *slot = number;
    }
    parts
}

fn utf16z(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain(std::iter::once(0))
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn pad(buffer: &mut Vec<u8>, to: usize) {
    buffer.resize(buffer.len().next_multiple_of(to), 0);
}

enum Value<'a> {
    None,
    Text(&'a str),
    Binary(&'a [u8]),
}

/// One block of version information: its length, value length, type and key, its value,
/// then its children, each on a four-byte boundary.
fn block(key: &str, value: Value<'_>, children: &[Vec<u8>]) -> Vec<u8> {
    let (value_bytes, value_length, kind) = match value {
        Value::None => (Vec::new(), 0u16, 1u16),
        Value::Text(text) => {
            let bytes = utf16z(text);
            let units = (bytes.len() / 2) as u16;
            (bytes, units, 1)
        }
        Value::Binary(bytes) => (bytes.to_vec(), bytes.len() as u16, 0),
    };
    let mut out = vec![0, 0];
    out.extend_from_slice(&value_length.to_le_bytes());
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(&utf16z(key));
    pad(&mut out, 4);
    out.extend_from_slice(&value_bytes);
    for child in children {
        pad(&mut out, 4);
        out.extend_from_slice(child);
    }
    let length = out.len() as u16;
    out[0..2].copy_from_slice(&length.to_le_bytes());
    out
}

/// The `VS_VERSIONINFO` resource for an application in `language`, whose strings are
/// `strings`.
pub fn version_info(strings: &VersionStrings, language: u16) -> Vec<u8> {
    let [a, b, c, d] = version_parts(&strings.version);
    let ms = (u32::from(a) << 16) | u32::from(b);
    let ls = (u32::from(c) << 16) | u32::from(d);
    let fixed: Vec<u8> = [
        0xFEEF_04BDu32, // signature
        0x0001_0000,    // structure version
        ms,
        ls,
        ms,
        ls,
        0x3F,        // the flags that are valid
        0,           // no flags
        0x0004_0004, // VOS_NT_WINDOWS32
        1,           // VFT_APP
        0,
        0,
        0,
    ]
    .iter()
    .flat_map(|word| word.to_le_bytes())
    .collect();
    let file_name = format!("{}.exe", strings.internal_name);
    let entries = [
        ("CompanyName", strings.company.as_str()),
        ("FileDescription", strings.description.as_str()),
        ("FileVersion", strings.version.as_str()),
        ("InternalName", strings.internal_name.as_str()),
        ("OriginalFilename", file_name.as_str()),
        ("ProductName", strings.product.as_str()),
        ("ProductVersion", strings.version.as_str()),
    ];
    let strings_children: Vec<Vec<u8>> = entries
        .iter()
        .map(|(key, value)| block(key, Value::Text(value), &[]))
        .collect();
    let table_key = format!("{language:04X}{CODE_PAGE_UNICODE:04X}");
    let table = block(&table_key, Value::None, &strings_children);
    let string_file_info = block("StringFileInfo", Value::None, &[table]);
    let translation = [language.to_le_bytes(), CODE_PAGE_UNICODE.to_le_bytes()].concat();
    let var = block("Translation", Value::Binary(&translation), &[]);
    let var_file_info = block("VarFileInfo", Value::None, &[var]);
    block(
        "VS_VERSION_INFO",
        Value::Binary(&fixed),
        &[string_file_info, var_file_info],
    )
}

/// One image of an icon: its size in pixels (0 for 256 or more), its bits per pixel, and its
/// bytes, a PNG image or a bitmap without its file header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconImage {
    pub width: u8,
    pub height: u8,
    pub bit_count: u16,
    pub data: Vec<u8>,
}

/// The images of an `.ico` file, in the order the file lists them.
pub fn parse_ico(file: &[u8]) -> Result<Vec<IconImage>, String> {
    let word = |at: usize| -> Result<u16, String> {
        file.get(at..at + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .ok_or_else(|| "the icon file ends early".to_string())
    };
    let dword = |at: usize| -> Result<u32, String> {
        file.get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .ok_or_else(|| "the icon file ends early".to_string())
    };
    if word(0)? != 0 || word(2)? != 1 {
        return Err("not an icon file".into());
    }
    let count = usize::from(word(4)?);
    (0..count)
        .map(|index| {
            let entry = 6 + 16 * index;
            let size = dword(entry + 8)? as usize;
            let offset = dword(entry + 12)? as usize;
            let data = file
                .get(offset..offset + size)
                .ok_or("an icon image lies outside the file")?
                .to_vec();
            Ok(IconImage {
                width: file[entry],
                height: file[entry + 1],
                bit_count: word(entry + 6)?,
                data,
            })
        })
        .collect()
}

/// A PNG image as an icon image, sized from its header. `None` when it is not a PNG image.
pub fn png_icon(png: &[u8]) -> Option<IconImage> {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    if png.len() < 24 || png[..8] != SIGNATURE || &png[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let height = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    if width == 0 || height == 0 {
        return None;
    }
    let side = |pixels: u32| if pixels >= 256 { 0 } else { pixels as u8 };
    Some(IconImage {
        width: side(width),
        height: side(height),
        bit_count: 32,
        data: png.to_vec(),
    })
}

/// The side an icon image made from an app's `side` pixel PNG takes: the PNG's own when it
/// fits an icon image, else the largest an icon image holds, to which it is scaled down.
pub fn icon_image_side(side: u32) -> u32 {
    side.min(MAX_ICON_IMAGE_SIDE)
}

/// An icon image of `side` pixels square from `pixels`, rows of straight-alpha BGRA pixels
/// with the top row first: a bitmap without its file header, as `RT_ICON` holds one. The
/// header gives twice the height, for the colour rows and the mask under them; the colour
/// rows go bottom first, and the mask is all clear because the alpha channel says what shows.
/// `None` when `pixels` does not hold `side` rows of `side` pixels.
pub fn dib_icon(pixels: &[u8], side: u32) -> Option<IconImage> {
    let side_usize = side as usize;
    if side == 0 || side > MAX_ICON_IMAGE_SIDE || pixels.len() != side_usize * side_usize * 4 {
        return None;
    }
    let row = side_usize * 4;
    // Mask rows are padded to four bytes.
    let mask_row = side_usize.div_ceil(32) * 4;
    let mut data = Vec::with_capacity(40 + row * side_usize + mask_row * side_usize);
    data.extend_from_slice(&40u32.to_le_bytes());
    data.extend_from_slice(&(side as i32).to_le_bytes());
    data.extend_from_slice(&(2 * side as i32).to_le_bytes());
    data.extend_from_slice(&1u16.to_le_bytes()); // planes
    data.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
    data.extend_from_slice(&0u32.to_le_bytes()); // no compression
    data.extend_from_slice(&((row + mask_row) as u32 * side).to_le_bytes());
    data.extend_from_slice(&[0u8; 16]); // resolution and colours: unused
    for y in (0..side_usize).rev() {
        data.extend_from_slice(&pixels[y * row..(y + 1) * row]);
    }
    data.resize(data.len() + mask_row * side_usize, 0);
    let byte = |side: u32| if side >= 256 { 0 } else { side as u8 };
    Some(IconImage {
        width: byte(side),
        height: byte(side),
        bit_count: 32,
        data,
    })
}

/// The icon image that `data`, the bytes [`dib_icon`] made, holds. `None` when they are no such
/// bitmap: another size, other colours, or a length that is not that of the size they name.
pub fn dib_image(data: &[u8]) -> Option<IconImage> {
    let word = |at: usize| Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?));
    let side = word(4)?;
    if !(1..=MAX_ICON_IMAGE_SIDE).contains(&side) {
        return None;
    }
    let rows = side as usize;
    let length = 40 + rows * rows * 4 + rows.div_ceil(32) * 4 * rows;
    // The header's length, twice the height, one plane of 32 bits, and no compression.
    let plain = word(0)? == 40 && word(8)? == 2 * side && word(12)? == 0x0020_0001;
    if !plain || word(16)? != 0 || data.len() != length {
        return None;
    }
    let byte = if side >= 256 { 0 } else { side as u8 };
    Some(IconImage {
        width: byte,
        height: byte,
        bit_count: 32,
        data: data.to_vec(),
    })
}

/// The `RT_GROUP_ICON` resource listing `images`, whose `RT_ICON` resources have the IDs
/// `first_id`, `first_id + 1` and so on.
pub fn icon_group(images: &[IconImage], first_id: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 + 14 * images.len());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());
    for (index, image) in images.iter().enumerate() {
        out.push(image.width);
        out.push(image.height);
        out.push(0); // colours: none for true colour
        out.push(0);
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&image.bit_count.to_le_bytes());
        out.extend_from_slice(&(image.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(first_id + index as u16).to_le_bytes());
    }
    out
}

/// The `RT_STRING` resources of a string table in `language`, from (ID, text) pairs. Windows
/// keeps strings in blocks of sixteen: block `n` (from 1) holds IDs `16 * (n - 1)` to
/// `16 * n - 1`, each as its length in UTF-16 units and then the units, with no terminator.
pub fn string_table(strings: &[(u16, &str)], language: u16) -> Vec<Resource> {
    let mut blocks: std::collections::BTreeMap<u16, [Option<&str>; 16]> = Default::default();
    for (id, text) in strings {
        blocks.entry(id / 16 + 1).or_insert([None; 16])[usize::from(id % 16)] = Some(text);
    }
    blocks
        .into_iter()
        .map(|(block, entries)| {
            let mut data = Vec::new();
            for entry in entries {
                let units: Vec<u16> = entry.unwrap_or("").encode_utf16().collect();
                data.extend_from_slice(&(units.len() as u16).to_le_bytes());
                data.extend(units.iter().flat_map(|unit| unit.to_le_bytes()));
            }
            Resource {
                kind: RT_STRING,
                id: block,
                language,
                data,
            }
        })
        .collect()
}

/// The resources of a further icon from the `.ico` file `file`: its images, numbered from
/// `first_id`, and the icon group `group_id` that lists them. They are English, as Windows takes
/// an icon from a language file beside the program only when it has a language.
pub fn icon_resources(file: &[u8], group_id: u16, first_id: u16) -> Result<Vec<Resource>, String> {
    let images = parse_ico(file)?;
    if images.is_empty() {
        return Err("the icon file holds no image".into());
    }
    let mut resources: Vec<Resource> = images
        .iter()
        .enumerate()
        .map(|(index, image)| Resource {
            kind: RT_ICON,
            id: first_id + index as u16,
            language: LANG_EN_US,
            data: image.data.clone(),
        })
        .collect();
    resources.push(Resource {
        kind: RT_GROUP_ICON,
        id: group_id,
        language: LANG_EN_US,
        data: icon_group(&images, first_id),
    });
    Ok(resources)
}

/// One resource for a `.res` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    pub kind: Kind,
    pub id: u16,
    pub language: u16,
    pub data: Vec<u8>,
}

/// A `.res` file holding `resources`, which the linker takes as an input.
pub fn res_file(resources: &[Resource]) -> Vec<u8> {
    let mut out = Vec::new();
    // Every .res file starts with an empty entry.
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&32u32.to_le_bytes());
    out.extend_from_slice(&[0xFF, 0xFF, 0, 0, 0xFF, 0xFF, 0, 0]);
    out.extend_from_slice(&[0; 16]);
    for resource in resources {
        let mut kind = Vec::new();
        match resource.kind {
            Kind::Number(number) => {
                kind.extend_from_slice(&0xFFFFu16.to_le_bytes());
                kind.extend_from_slice(&number.to_le_bytes());
            }
            Kind::Name(name) => kind.extend_from_slice(&utf16z(name)),
        }
        kind.extend_from_slice(&0xFFFFu16.to_le_bytes());
        kind.extend_from_slice(&resource.id.to_le_bytes());
        pad(&mut kind, 4);
        out.extend_from_slice(&(resource.data.len() as u32).to_le_bytes());
        // The two sizes, the type and the ID, and sixteen bytes of what follows.
        out.extend_from_slice(&(24 + kind.len() as u32).to_le_bytes());
        out.extend_from_slice(&kind);
        out.extend_from_slice(&0u32.to_le_bytes()); // data version
        let flags: u16 = if resource.kind == RT_ICON || resource.kind == RT_GROUP_ICON {
            0x1010 // moveable, discardable
        } else {
            0x0030 // moveable, pure
        };
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&resource.language.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // version
        out.extend_from_slice(&0u32.to_le_bytes()); // characteristics
        out.extend_from_slice(&resource.data);
        pad(&mut out, 4);
    }
    out
}

/// The resources of a program: its version information in English, and, when its name is
/// translated (`descriptions`, the name in every language in [`languages::TAGS`]' order), in
/// every language under each of its Windows language IDs; and its icon. The English block
/// under US English always names the program as `strings` does.
pub fn program_resources(
    strings: &VersionStrings,
    descriptions: Option<&[&str; languages::COUNT]>,
    icon: &[IconImage],
) -> Vec<Resource> {
    let mut resources = vec![Resource {
        kind: RT_VERSION,
        id: VERSION_ID,
        language: LANG_EN_US,
        data: version_info(strings, LANG_EN_US),
    }];
    if let Some(descriptions) = descriptions {
        for (description, ids) in descriptions.iter().zip(languages::LANGIDS) {
            let translated = VersionStrings {
                description: description.to_string(),
                ..strings.clone()
            };
            for id in ids.iter().filter(|id| **id != LANG_EN_US) {
                resources.push(Resource {
                    kind: RT_VERSION,
                    id: VERSION_ID,
                    language: *id,
                    data: version_info(&translated, *id),
                });
            }
        }
    }
    for (index, image) in icon.iter().enumerate() {
        resources.push(Resource {
            kind: RT_ICON,
            id: 1 + index as u16,
            language: LANG_EN_US,
            data: image.data.clone(),
        });
    }
    if !icon.is_empty() {
        resources.push(Resource {
            kind: RT_GROUP_ICON,
            id: ICON_GROUP_ID,
            language: LANG_EN_US,
            data: icon_group(icon, 1),
        });
    }
    resources
}

/// What every program of a subsystem says of where it is from.
#[derive(Debug, Clone, Copy)]
pub struct Product<'a> {
    /// The product's name.
    pub name: &'a str,
    /// Who publishes it.
    pub company: &'a str,
    /// The variable the installer's build sets to the version of the release. Without it a
    /// program has its crate's.
    pub version_variable: &'a str,
}

/// A program as the desktop shows it.
#[derive(Debug, Clone, Copy)]
pub struct Program<'a> {
    /// The binary's name, without an ending.
    pub bin: &'a str,
    /// Its name for people, in English.
    pub description: &'a str,
    /// The same in every language ([`program_resources`]), or `None` for a name that is not
    /// translated.
    pub descriptions: Option<&'a [&'a str; languages::COUNT]>,
    /// Its icon, an `.ico` file.
    pub icon: &'a Path,
}

impl Product<'_> {
    /// For a build script: the version its programs carry.
    pub fn build_version(&self) -> String {
        println!("cargo:rerun-if-env-changed={}", self.version_variable);
        std::env::var(self.version_variable)
            .or_else(|_| std::env::var("CARGO_PKG_VERSION"))
            .unwrap_or_default()
    }

    /// For a build script: gives the program its version information and icon, with `extra`
    /// resources beside them. Writes a `.res` file into `OUT_DIR` and has the linker take it,
    /// when the target links with the Microsoft linker; elsewhere it does nothing.
    pub fn embed(&self, program: &Program<'_>, extra: Vec<Resource>) {
        let icon = program.icon.display();
        let version = self.build_version();
        println!("cargo:rerun-if-changed={icon}");
        let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
        let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
        if !windows || !msvc {
            return;
        }
        let images = std::fs::read(program.icon)
            .map_err(|why| why.to_string())
            .and_then(|file| parse_ico(&file))
            .unwrap_or_else(|why| panic!("reading the icon {icon}: {why}"));
        let mut resources = program_resources(
            &self.strings(program, version),
            program.descriptions,
            &images,
        );
        resources.extend(extra);
        let out_dir = std::env::var("OUT_DIR").expect("a build script has OUT_DIR");
        let path = Path::new(&out_dir).join(format!("{}.res", program.bin));
        std::fs::write(&path, res_file(&resources))
            .unwrap_or_else(|why| panic!("writing {}: {why}", path.display()));
        println!(
            "cargo:rustc-link-arg-bin={}={}",
            program.bin,
            path.display()
        );
    }

    fn strings(&self, program: &Program<'_>, version: String) -> VersionStrings {
        VersionStrings {
            description: program.description.to_owned(),
            product: self.name.to_owned(),
            company: self.company.to_owned(),
            internal_name: program.bin.to_owned(),
            version,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMES: [&str; languages::COUNT] = [
        "Kernel",
        "커널",
        "カーネル",
        "内核",
        "核心",
        "Kernel es",
        "Noyau",
        "Kernel de",
        "Kernel pt",
        "Ядро",
        "Kernel it",
        "Nhân",
        "Kernel id",
        "Çekirdek",
    ];

    fn strings() -> VersionStrings {
        let product = Product {
            name: "A Subsystem",
            company: "ThisIsThePy",
            version_variable: "NONE",
        };
        let program = Program {
            bin: "a-kernel",
            description: NAMES[0],
            descriptions: Some(&NAMES),
            icon: Path::new("a.ico"),
        };
        product.strings(&program, "0.1.8".to_owned())
    }

    /// An `.ico` file with two images.
    fn icon_file() -> Vec<u8> {
        let images =
            [16, 32].map(|side| dib_icon(&vec![0x7F; (side * side * 4) as usize], side).unwrap());
        let mut file = icon_group(&images, 0);
        // A file says where an image is, in four bytes, in place of its number, in two.
        let entries = file.split_off(6);
        let mut at = 6 + 16 * images.len();
        for (entry, image) in entries.chunks(14).zip(&images) {
            file.extend_from_slice(&entry[..12]);
            file.extend_from_slice(&(at as u32).to_le_bytes());
            at += image.data.len();
        }
        for image in &images {
            file.extend_from_slice(&image.data);
        }
        file
    }

    fn utf16(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn fr3_a_release_number_becomes_four_parts() {
        assert_eq!(version_parts("0.1.8"), [0, 1, 8, 0]);
        assert_eq!(version_parts("1.2.3.4"), [1, 2, 3, 4]);
        assert_eq!(version_parts("2.0.0-rc1"), [2, 0, 0, 0]);
        assert_eq!(version_parts(""), [0, 0, 0, 0]);
    }

    #[test]
    fn fr3_version_information_names_the_program_in_its_language() {
        let info = version_info(&strings(), LANG_EN_US);
        assert_eq!(
            u16::from_le_bytes([info[0], info[1]]) as usize,
            info.len(),
            "the outer block's length is the whole resource"
        );
        assert_eq!(&info[6..6 + 30], utf16("VS_VERSION_INFO").as_slice());
        assert!(contains(&info, &utf16("Kernel")));
        assert!(contains(&info, &utf16("040904B0")));
        assert!(contains(&info, &utf16("ThisIsThePy")));
        assert!(contains(&info, &0xFEEF_04BDu32.to_le_bytes()));
        let korean = version_info(
            &VersionStrings {
                description: NAMES[1].into(),
                ..strings()
            },
            0x0412,
        );
        assert!(contains(&korean, &utf16("커널")));
        assert!(contains(&korean, &utf16("041204B0")));
        assert!(contains(&korean, &[0x12, 0x04, 0xB0, 0x04]));
    }

    #[test]
    fn fr17_the_translated_names_are_version_information_in_every_language_id() {
        let resources = program_resources(&strings(), Some(&NAMES), &[]);
        // One block per language ID, none twice.
        let ids: usize = languages::LANGIDS.iter().map(|ids| ids.len()).sum();
        assert_eq!(resources.len(), ids);
        for (language, ids) in languages::LANGIDS.iter().enumerate() {
            for id in *ids {
                let block = (resources.iter())
                    .find(|resource| resource.kind == RT_VERSION && resource.language == *id)
                    .unwrap_or_else(|| panic!("no version block under {id:#06x}"));
                assert!(contains(&block.data, &utf16(NAMES[language])));
                assert!(contains(&block.data, &utf16(&format!("{id:04X}04B0"))));
                assert!(contains(&block.data, &utf16("A Subsystem")));
            }
        }
        // A program whose name is not translated has English alone.
        let english = program_resources(&strings(), None, &[]);
        assert_eq!(english.len(), 1);
        assert_eq!(english[0].language, LANG_EN_US);
    }

    #[test]
    fn fr3_a_png_icon_is_sized_from_its_header() {
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&256u32.to_be_bytes());
        png.extend_from_slice(&48u32.to_be_bytes());
        let image = png_icon(&png).unwrap();
        assert_eq!((image.width, image.height), (0, 48));
        assert!(png_icon(b"not a png at all, not at all").is_none());
        let group = icon_group(&[image], 1);
        assert_eq!(group.len(), 6 + 14);
        assert_eq!(&group[..6], &[0, 0, 1, 0, 1, 0]);
        assert_eq!(&group[18..20], &1u16.to_le_bytes());
    }

    #[test]
    fn fr3_an_icon_larger_than_an_icon_image_is_scaled_down_to_256() {
        assert_eq!(icon_image_side(512), 256);
        assert_eq!(icon_image_side(256), 256);
        assert_eq!(icon_image_side(192), 192);
    }

    #[test]
    fn fr3_a_bitmap_icon_image_holds_its_rows_bottom_first_over_a_clear_mask() {
        // Two by two: the top row red and green, the bottom blue and white.
        let pixels = [
            [0, 0, 0xFF, 0xFF],
            [0, 0xFF, 0, 0xFF],
            [0xFF, 0, 0, 0x80],
            [0xFF, 0xFF, 0xFF, 0xFF],
        ]
        .concat();
        let image = dib_icon(&pixels, 2).unwrap();
        assert_eq!((image.width, image.height, image.bit_count), (2, 2, 32));
        let data = &image.data;
        assert_eq!(u32::from_le_bytes(data[0..4].try_into().unwrap()), 40);
        assert_eq!(i32::from_le_bytes(data[4..8].try_into().unwrap()), 2);
        // Twice the height: the colour rows, then the mask.
        assert_eq!(i32::from_le_bytes(data[8..12].try_into().unwrap()), 4);
        assert_eq!(u16::from_le_bytes(data[14..16].try_into().unwrap()), 32);
        assert_eq!(&data[40..48], &pixels[8..16]);
        assert_eq!(&data[48..56], &pixels[0..8]);
        // One four-byte mask row per row, all clear.
        assert_eq!(data.len(), 40 + 16 + 8);
        assert!(data[56..].iter().all(|b| *b == 0));
        // A 256 pixel image is the largest, and its size is written as 0.
        let big = dib_icon(&vec![0; 256 * 256 * 4], 256).unwrap();
        assert_eq!((big.width, big.height), (0, 0));
        assert_eq!(big.data.len(), 40 + 256 * 256 * 4 + 32 * 256);
        assert!(dib_icon(&vec![0; 512 * 512 * 4], 512).is_none());
        assert!(dib_icon(&pixels[..12], 2).is_none());
    }

    #[test]
    fn fr3_a_programs_icon_file_reads_back() {
        let widths = |images: &[IconImage]| images.iter().map(|one| one.width).collect::<Vec<_>>();
        assert_eq!(widths(&parse_ico(&icon_file()).unwrap()), [16, 32]);
        assert!(parse_ico(b"nonsense").is_err());
        let resources = icon_resources(&icon_file(), 3, 101).unwrap();
        let ids: Vec<_> = resources.iter().map(|one| (one.kind, one.id)).collect();
        assert_eq!(ids, [(RT_ICON, 101), (RT_ICON, 102), (RT_GROUP_ICON, 3)]);
        assert!(resources.iter().all(|one| one.language == LANG_EN_US));
        assert!(icon_resources(b"nonsense", 2, 101).is_err());
    }

    #[test]
    fn fr3_a_res_file_holds_each_resource_on_a_four_byte_boundary() {
        let mut resources =
            program_resources(&strings(), Some(&NAMES), &parse_ico(&icon_file()).unwrap());
        assert!(resources
            .iter()
            .any(|r| r.kind == RT_VERSION && r.language == 0x0412));
        resources.push(Resource {
            kind: Kind::Name("MUI"),
            id: 1,
            language: LANG_EN_US,
            data: vec![1, 2, 3],
        });
        let file = res_file(&resources);
        assert_eq!(&file[..8], &[0, 0, 0, 0, 32, 0, 0, 0]);
        // Walk the entries the way the linker does.
        let mut at = 32;
        let mut seen = 0;
        while at < file.len() {
            let size = u32::from_le_bytes(file[at..at + 4].try_into().unwrap()) as usize;
            let header = u32::from_le_bytes(file[at + 4..at + 8].try_into().unwrap()) as usize;
            at += header + size;
            at = at.div_ceil(4) * 4;
            seen += 1;
        }
        assert_eq!(at, file.len());
        assert_eq!(seen, resources.len());
        // The last one's type is a name: its header is longer by what the name takes.
        let last = &file[file.len() - 4 - 36..];
        assert_eq!(&last[..8], &[3, 0, 0, 0, 36, 0, 0, 0]);
        assert_eq!(&last[8..16], &utf16("MUI\0")[..]);
        assert_eq!(&last[16..20], &[0xFF, 0xFF, 1, 0]);
        assert_eq!(&last[36..], &[1, 2, 3, 0]);
    }

    #[test]
    fn fr37_a_bitmap_made_for_an_icon_is_known_again_and_nothing_else_is() {
        for side in [1, 2, 33, 256] {
            let pixels = vec![0x7F; (side * side * 4) as usize];
            let made = dib_icon(&pixels, side).unwrap();
            let known = dib_image(&made.data).unwrap();
            let of = |image: &IconImage| (image.width, image.height, image.bit_count);
            assert_eq!(of(&known), of(&made), "{side}");
            assert_eq!(known.data, made.data);
            assert!(dib_image(&made.data[..made.data.len() - 1]).is_none());
            assert!(dib_image(&[&made.data[..], &[0]].concat()).is_none());
            // Each word of the header that says another size or other colours.
            for at in [0, 4, 8, 12, 14, 16] {
                let mut other = made.data.clone();
                other[at] ^= 1;
                assert!(dib_image(&other).is_none(), "{side}: byte {at}");
            }
        }
        assert!(dib_image(b"").is_none());
        assert!(dib_image(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR").is_none());
        // A side whose length would not be a number.
        let mut huge = vec![0; 64];
        huge[0] = 40;
        huge[4..8].fill(0xFF);
        assert!(dib_image(&huge).is_none());
    }
}
