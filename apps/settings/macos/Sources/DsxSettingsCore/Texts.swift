import Foundation

/// The app's texts in the user's language, from the tables that the apps of every host read
/// (`apps/settings/texts`). The app's bundle carries them in its resources.
public struct Texts: Sendable {
    /// The fourteen languages, English first. Each names its table.
    public static let languages = [
        "en", "ko", "ja", "zh-CN", "zh-TW", "es", "fr", "de", "pt-BR", "ru", "it", "vi", "id", "tr",
    ]

    private let table: [String: String]
    /// The one of `languages` that they are in.
    public let language: String

    public init(folder: URL, language: String) {
        self.language = language
        table = Texts.table(folder: folder, language: "en")
            .merging(Texts.table(folder: folder, language: language)) { _, own in own }
    }

    public static func table(folder: URL, language: String) -> [String: String] {
        let file = folder.appendingPathComponent("\(language).json")
        guard let data = try? Data(contentsOf: file) else { return [:] }
        return (try? JSONDecoder().decode([String: String].self, from: data)) ?? [:]
    }

    /// The language of the first of `preferred` that the app is written in, as
    /// `Locale.preferredLanguages` lists them; English when it is written in none.
    public static func resolve(_ preferred: [String]) -> String {
        preferred.lazy.compactMap(language).first ?? "en"
    }

    private static func language(_ tag: String) -> String? {
        let parts = tag.lowercased().split(whereSeparator: { $0 == "-" || $0 == "_" }).map(String.init)
        guard let code = parts.first else { return nil }
        switch code {
        case "zh":
            let traditional = parts.contains { ["hant", "tw", "hk", "mo"].contains($0) }
            return traditional && !parts.contains("hans") ? "zh-TW" : "zh-CN"
        case "pt": return "pt-BR"
        case "in": return "id"
        default: return languages.first { $0 == code }
        }
    }

    public subscript(_ key: String) -> String { table[key] ?? key }

    /// The text with `{0}` replaced by the first of `values`, `{1}` by the second.
    public func fill(_ key: String, _ values: String...) -> String {
        var text = self[key]
        for (index, value) in values.enumerated() {
            text = text.replacingOccurrences(of: "{\(index)}", with: value)
        }
        return text
    }

    /// The text with its Korean words kept whole, for drawing only: a line of it ends only between
    /// words. A word joiner takes no space and forbids a break where it stands.
    public static func keepWords(_ text: String) -> String {
        func isHangul(_ c: Character) -> Bool {
            c.unicodeScalars.contains {
                (0xAC00...0xD7A3).contains($0.value) || (0x1100...0x11FF).contains($0.value)
                    || (0x3130...0x318F).contains($0.value)
            }
        }
        func isWord(_ c: Character) -> Bool { c.isLetter || c.isNumber }
        var kept = ""
        var previous: Character?
        for c in text {
            if let previous, isWord(previous), isWord(c), isHangul(previous) || isHangul(c) {
                kept.append("\u{2060}")
            }
            kept.append(c)
            previous = c
        }
        return kept
    }
}
