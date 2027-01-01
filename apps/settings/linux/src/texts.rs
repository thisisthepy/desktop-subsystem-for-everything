//! The app's texts in the user's language, from the tables that the apps of every host read
//! (`apps/settings/texts`).

use std::collections::BTreeMap;

/// The fourteen languages, English first, each with its table.
const TABLES: [(&str, &str); 14] = [
    ("en", include_str!("../../texts/en.json")),
    ("ko", include_str!("../../texts/ko.json")),
    ("ja", include_str!("../../texts/ja.json")),
    ("zh-CN", include_str!("../../texts/zh-CN.json")),
    ("zh-TW", include_str!("../../texts/zh-TW.json")),
    ("es", include_str!("../../texts/es.json")),
    ("fr", include_str!("../../texts/fr.json")),
    ("de", include_str!("../../texts/de.json")),
    ("pt-BR", include_str!("../../texts/pt-BR.json")),
    ("ru", include_str!("../../texts/ru.json")),
    ("it", include_str!("../../texts/it.json")),
    ("vi", include_str!("../../texts/vi.json")),
    ("id", include_str!("../../texts/id.json")),
    ("tr", include_str!("../../texts/tr.json")),
];

pub fn languages() -> impl Iterator<Item = &'static str> {
    TABLES.iter().map(|(tag, _)| *tag)
}

/// What the table of the language `tag` has.
pub fn table(tag: &str) -> BTreeMap<String, String> {
    let text = TABLES.iter().find(|(own, _)| *own == tag);
    text.and_then(|(_, text)| serde_json::from_str(text).ok())
        .unwrap_or_default()
}

/// The language of the first locale the app is written in, such as `zh_HK.UTF-8`; English when it
/// is written in none of them.
pub fn resolve<'a>(locales: impl IntoIterator<Item = &'a str>) -> &'static str {
    locales.into_iter().find_map(language).unwrap_or("en")
}

fn language(locale: &str) -> Option<&'static str> {
    let name = locale.split(['.', '@']).next().unwrap_or_default();
    let mut parts = name.split(['_', '-']);
    match parts.next()?.to_lowercase().as_str() {
        "zh" => {
            let traditional =
                |part: &str| matches!(part.to_uppercase().as_str(), "HANT" | "TW" | "HK" | "MO");
            Some(if parts.any(traditional) {
                "zh-TW"
            } else {
                "zh-CN"
            })
        }
        "pt" => Some("pt-BR"),
        "in" => Some("id"),
        code => languages().find(|tag| *tag == code),
    }
}

/// The texts of one language.
pub struct Texts {
    language: String,
    table: BTreeMap<String, String>,
}

impl Texts {
    pub fn new(tag: &str) -> Texts {
        let mut texts = table("en");
        texts.extend(table(tag));
        Texts {
            language: tag.to_owned(),
            table: texts,
        }
    }

    /// The tag of the language they are in.
    pub fn language(&self) -> &str {
        &self.language
    }

    pub fn get(&self, key: &str) -> String {
        self.table
            .get(key)
            .cloned()
            .unwrap_or_else(|| key.to_owned())
    }

    /// The text with `{0}` replaced by the first of `values`, `{1}` by the second.
    pub fn fill(&self, key: &str, values: &[&str]) -> String {
        let mut text = self.get(key);
        for (index, value) in values.iter().enumerate() {
            text = text.replace(&format!("{{{index}}}"), value);
        }
        text
    }
}

/// Pango markup that draws `text` as it is, with its Korean words kept whole: a line of it ends
/// only between words. A screen reader gets the plain text.
pub fn markup(text: &str) -> String {
    let hangul = |c: char| matches!(c, '\u{1100}'..='\u{11FF}' | '\u{3130}'..='\u{318F}' | '\u{AC00}'..='\u{D7A3}');
    let mut marked = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let word = first.is_alphanumeric();
        let end = rest.find(|c: char| c.is_alphanumeric() != word);
        let (run, after) = rest.split_at(end.unwrap_or(rest.len()));
        if run.contains(hangul) {
            marked.push_str(&format!("<span allow_breaks=\"false\">{run}</span>"));
        } else {
            for c in run.chars() {
                match c {
                    '&' => marked.push_str("&amp;"),
                    '<' => marked.push_str("&lt;"),
                    '>' => marked.push_str("&gt;"),
                    c => marked.push(c),
                }
            }
        }
        rest = after;
    }
    marked
}
