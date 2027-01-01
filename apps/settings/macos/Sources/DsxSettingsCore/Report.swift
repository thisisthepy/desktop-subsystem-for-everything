import Foundation

/// One line of `settings --json`: what a subsystem's program says of its installed systems.
public struct Report: Decodable, Equatable, Sendable {
    /// Of the subsystem.
    public var version: String
    /// The subsystem runs, and did not answer its own program.
    public var unreachable: Bool
    public var instances: [Instance]
    /// What can be installed. Nil for a program that does not say.
    public var offered: [Offered]?
    /// Whether the first settings were gone through or left for later. A program that says nothing of them
    /// is of before.
    public var guided: Bool?
    /// The name that is offered for the first user of a system.
    public var offeredUser: String?

    enum CodingKeys: String, CodingKey {
        case version, unreachable, instances, offered, guided
        case offeredUser = "offered_user"
    }

    public static func parse(_ line: String) -> Report? {
        try? JSONDecoder().decode(Report.self, from: Data(line.utf8))
    }
}

/// A system that can be installed: how many bytes come to this computer for it, whether the rest of it comes
/// piece by piece, and what it begins with.
public struct Offered: Decodable, Equatable, Sendable {
    public var id: String
    public var name: String
    public var `default`: Bool
    public var download: Int64
    public var inPieces: Bool
    public var first: Instance

    enum CodingKeys: String, CodingKey {
        case id, name, `default`, download, first
        case inPieces = "in_pieces"
    }
}

/// What a system takes of this computer, as `status <id> --json` says it.
public struct Usage: Decodable, Equatable, Sendable {
    /// In KiB. What several programs share is counted once.
    public struct Memory: Decodable, Equatable, Sendable {
        public var own: Int64
        public var shared: Int64
        public var anonymous: Int64
        public var file: Int64

        enum CodingKeys: String, CodingKey {
            case own = "private_kb"
            case shared = "shared_kb"
            case anonymous = "anonymous_kb"
            case file = "file_kb"
        }

        public var all: Int64 { own + shared }
    }

    /// A desktop of the system that has files and programs of its own.
    public struct Part: Decodable, Equatable, Sendable {
        public var name: String
        public var disk: Int64
        public var memory: Memory?

        enum CodingKeys: String, CodingKey {
            case name, memory
            case disk = "disk_bytes"
        }
    }

    public var disk: Int64
    /// Nil while it does not run.
    public var memory: Memory?
    public var desktops: [Part]

    enum CodingKeys: String, CodingKey {
        case memory, desktops
        case disk = "disk_bytes"
    }

    private struct Answer: Decodable { let distributions: [Usage] }

    static func parse(_ printed: String) throws -> Usage {
        let answer = try JSONDecoder().decode(Answer.self, from: Data(printed.utf8))
        guard let only = answer.distributions.first else { throw Failure("the system is not there") }
        return only
    }
}

/// One installed system.
public struct Instance: Decodable, Equatable, Sendable {
    public var id: String
    public var name: String
    public var sandbox: Bool
    /// Whether this one opens when none is named.
    public var `default`: Bool
    public var state: String
    public var problem: String
    public var options: [Setting]
    public var shares: [Share]
    public var folders: [String]
    public var ports: [GuestPort]
    /// Nil for a system that was installed whole.
    public var features: Features?
    /// Those it has, and those it can have.
    public var desktops: [Desktop]?
    /// Where its files are.
    public var location: String?
    /// The most that its files may take, in bytes. Nil without a limit.
    public var limit: Int64?
    /// Whether its first settings were gone through or left for later.
    public var guided: Bool?
    /// The disks of the computer's that it has while it runs.
    public var disks: [AttachedDisk]?
}

/// A disk of the computer's, or the file of one, that the user gave a system.
public struct AttachedDisk: Decodable, Equatable, Sendable {
    public var disk: String
    public var name: String
    public var places: [String]

    /// Where the system has it: what of it is mounted, or the disk itself.
    public var place: String { places.isEmpty ? "/dev/" + name : places.joined(separator: ", ") }

    /// The words that have the computer have it back.
    public var detach: [String] { ["unmount", disk] }
}

/// A desktop of a system, whose kernel it shares. One that keeps the system's programs is a part of it, and
/// any other has files and a state of its own.
public struct Desktop: Decodable, Equatable, Sendable {
    public var id: String
    public var name: String
    public var recommended: Bool
    public var added: Bool
    public var keepsPrograms: Bool
    /// Empty for one that is a part of its system or is not added.
    public var state: String
    public var problem: String
    /// What has to be known of it before it is added, by the language.
    public var notice: [String: String]?

    enum CodingKeys: String, CodingKey {
        case id, name, recommended, added, state, problem, notice
        case keepsPrograms = "keeps_programs"
    }

    /// How it is, and whether the programs that are installed in the system are in it: that is known
    /// before it is added.
    public func text(_ texts: Texts) -> String {
        var lines: [String] = []
        if added {
            lines.append(texts[state.isEmpty ? "Desktop_Added" : "State_\(state)"])
        } else if recommended {
            lines.append(texts["Desktop_Recommended"])
        }
        if !problem.isEmpty { lines.append(problem) }
        lines.append(about(texts))
        return lines.joined(separator: "\n")
    }

    /// Whose programs it has, and what the subsystem's program says of it in the app's language, or in
    /// English.
    public func about(_ texts: Texts) -> String {
        let own = texts[keepsPrograms ? "Desktop_Same" : "Desktop_Apart"]
        guard let notice = notice?[texts.language] ?? notice?["en"] else { return own }
        return own + "\n" + notice
    }

    /// Whether its files are deleted with it, which the user is told before.
    public var deletesFiles: Bool { added && !keepsPrograms }
}

/// What a system comes with, piece by piece: its features, and how they go.
public struct Features: Decodable, Equatable, Sendable {
    /// How many bytes it takes to start, and how many are of no feature.
    public var always: Int64
    public var shared: Int64
    public var options: [Setting]
    public var all: [Feature]
    public var offline: Offline

    enum CodingKeys: String, CodingKey {
        case always, shared, options, offline
        case all = "features"
    }

    /// Those that are on this computer, or every one that `search` finds.
    public func found(_ search: String) -> [Feature] {
        let search = search.trimmingCharacters(in: .whitespaces)
        if search.isEmpty { return all.filter { $0.size > 0 } }
        return all.filter { $0.name.range(of: search, options: .caseInsensitive) != nil }
    }

    /// Whether any came by itself.
    public var hasUnchosen: Bool { !offline.on && all.contains { $0.size > 0 && !$0.chosen } }
}

/// Whether everything is to be on this computer, for use without the internet, and how many of its bytes are.
public struct Offline: Decodable, Equatable, Sendable {
    public var on: Bool
    public var here: Int64
    public var whole: Int64

    /// What turning it on brings, how far that is, or that it is done. `size` writes a number of bytes.
    public func text(_ texts: Texts, size: (Int64) -> String) -> String {
        if !on { return texts.fill("Offline_Off", size(whole - here)) }
        if here < whole { return texts.fill("Offline_Coming", size(here), size(whole)) }
        return texts.fill("Offline_All", size(whole))
    }
}

/// A feature of a system: a package it comes with. The sizes are in bytes.
public struct Feature: Decodable, Equatable, Sendable {
    public var name: String
    /// "none", "as used", "all" or "always".
    public var state: String
    /// The user chose it, so it does not go by itself.
    public var chosen: Bool
    public var size: Int64
    /// How much comes back when it is removed, and how much comes when it is added.
    public var frees: Int64
    public var comes: Int64
    /// As "2026-12-27".
    public var lastUsed: String?

    enum CodingKeys: String, CodingKey {
        case name, state, chosen, size, frees, comes
        case lastUsed = "last_used"
    }

    public var offersAdd: Bool { ["none", "as used"].contains(state) }
    public var offersRemove: Bool { ["as used", "all"].contains(state) }

    /// How it is, whose choice that was, and when it was used last, a day that `date` writes.
    public func text(_ texts: Texts, date: (String) -> String) -> String {
        var text = texts["Feature_\(state)"]
        if chosen && state != "always" {
            text = texts.fill("Item_Name", text, texts["Feature_Chosen"])
        }
        if let lastUsed {
            text = texts.fill("Item_Name", text, texts.fill("Feature_Last", date(lastUsed)))
        }
        return text
    }
}

/// A setting of a system: a switch, which is "on" or "off", or a text.
public struct Setting: Decodable, Equatable, Sendable {
    public var name: String
    public var `switch`: Bool
    public var value: String

    public func title(_ texts: Texts) -> String { texts["Option_\(name)"] }

    /// Whether this is the default user, and nobody is yet.
    public var needsUser: Bool { name == "default-user" && value.isEmpty }
}

/// The host's drives or one of its standard folders, and whether the system sees it.
public struct Share: Decodable, Equatable, Sendable {
    public var name: String
    public var on: Bool
}

/// A port of a system, and where the host's programs reach it. Foundation has a `Port` of its own.
public struct GuestPort: Decodable, Equatable, Sendable {
    public var port: UInt16
    /// Whether it is of UDP; of TCP otherwise, and where nothing is said of it.
    public var udp: Bool?
    public var program: String
    public var listening: Bool
    public var open: Bool
    public var hostPort: UInt16
    public var taken: Bool
    public var changeable: Bool

    enum CodingKeys: String, CodingKey {
        case port, udp, program, listening, open, taken, changeable
        case hostPort = "host_port"
    }

    /// What tells it from the others of its system, and the word a subsystem's program knows it by.
    public var word: String { udp == true ? "\(port)/udp" : String(port) }

    public func title(_ texts: Texts) -> String {
        texts.fill("Port_Name", "\(port) (\(udp == true ? "UDP" : "TCP"))")
    }

    /// Who listens.
    public func text(_ texts: Texts) -> String {
        listening ? texts.fill("Port_Listening", program) : texts["Port_Idle"]
    }

    /// That another program of the host has the port, or nil.
    public func warning(_ texts: Texts) -> String? {
        taken ? texts.fill("Port_Taken", String(hostPort)) : nil
    }
}

extension Instance {
    /// How it is, and that it is a sandbox when it is one.
    public func stateText(_ texts: Texts) -> String {
        let own = texts["State_\(state)"]
        return sandbox ? texts.fill("Item_Name", texts["Sandbox"], own) : own
    }

    /// The settings of a page, by their names. One that no page names is on the first page, so that a newer
    /// program's is not lost.
    public var userOptions: [Setting] { options.filter { $0.name == "default-user" } }
    public var networkOptions: [Setting] {
        options.filter { ["host-name", "hosts-file", "resolv-conf", "proxy"].contains($0.name) }
    }
    public var gpuOptions: [Setting] { options.filter { $0.name == "cuda-runtime" } }
    public var generalOptions: [Setting] {
        options.filter { !userOptions.contains($0) && !networkOptions.contains($0) && !gpuOptions.contains($0) }
    }

    /// The most that its files may take, as it is typed; empty without a limit.
    public var limitText: String {
        guard let limit else { return "" }
        if limit % (1 << 30) == 0 { return "\(limit >> 30)GB" }
        if limit % (1 << 20) == 0 { return "\(limit >> 20)MB" }
        return String(limit)
    }

    /// The folder of its own that it has in `folder`.
    public func place(in folder: String) -> String {
        (folder as NSString).appendingPathComponent(id)
    }

    /// The words that write all its files to a file, compressed as the end of its name says.
    public func backUp(to file: String) -> [String] {
        let name = file.lowercased()
        // The page asked the user first when it runs.
        let words = ["export", id, file, "--stop"]
        if name.hasSuffix(".gz") || name.hasSuffix(".tgz") { return words + ["--gzip"] }
        return name.hasSuffix(".xz") ? words + ["--xz"] : words
    }

    /// The words that make this system the one that opens when none is named.
    public func makeDefault() -> [String] { ["set-default", id] }

    /// The words that open a terminal window, which asks for the default user.
    public func setUpUser() -> [String] { ["set-up-user", id] }

    /// The words that turn a setting on or off.
    public func turn(_ setting: Setting, _ on: Bool) -> [String] {
        ["option", id, setting.name, on ? "on" : "off"]
    }

    /// The words that have everything be on this computer, for use without the internet, or no more.
    public func useOffline(_ on: Bool) -> [String] { ["option", id, "offline", on ? "on" : "off"] }

    /// The words that give a setting the text that was typed, or nil when it has that already. An
    /// empty one is what it is without a choice, except for a command, which there is then none of.
    public func set(_ setting: Setting, to typed: String) -> [String]? {
        let typed = typed.trimmingCharacters(in: .whitespaces)
        if typed == setting.value { return nil }
        let none = typed.isEmpty && setting.name != "boot-command"
        return ["option", id, setting.name, none ? "--reset" : typed]
    }

    /// The words that add a feature, or remove it.
    public func feature(_ name: String, adds: Bool) -> [String] {
        ["features", id, adds ? "add" : "remove", name]
    }

    /// The words that add a desktop, or remove it.
    public func desktop(_ desktop: Desktop, adds: Bool) -> [String] {
        ["desktop", id, adds ? "add" : "remove", desktop.id]
    }

    /// The words that remove every feature that came by itself.
    public func removeUnchosen() -> [String] { ["features", id, "remove", "--unchosen"] }

    /// The words that share a folder of the host's, by its name or its path, or end that.
    public func share(_ what: String, _ on: Bool) -> [String] { ["share", id, what, on ? "on" : "off"] }

    /// The words that open or close a port. The host's port stays the one chosen.
    public func open(_ port: GuestPort, _ on: Bool) -> [String] {
        ["port", id, port.word, on ? "on" : "off"]
    }

    /// The port that was typed, or nil for what is none.
    public static func number(_ typed: String) -> UInt16? {
        let typed = typed.trimmingCharacters(in: .whitespaces)
        guard typed.allSatisfy({ $0.isASCII && $0.isNumber }), let number = UInt16(typed), number != 0
        else { return nil }
        return number
    }

    /// The words that give a port another number on the host. A closed port stays closed.
    public func move(_ port: GuestPort, to number: UInt16) -> [String] {
        open(port, port.open) + [String(number)]
    }
}
