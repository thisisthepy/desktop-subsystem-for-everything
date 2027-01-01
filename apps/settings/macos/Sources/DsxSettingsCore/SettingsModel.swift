import Combine
import Foundation

/// An installed system in the list, told apart by its kind and its id.
public struct Item: Identifiable, Equatable, Sendable {
    public struct ID: Hashable, Sendable {
        public let kind: Kind
        public let id: String
    }

    public let kind: Kind
    public let instance: Instance
    public var id: ID { ID(kind: kind, id: instance.id) }
}

/// What the window shows. It holds only what the subsystems' programs said last, and has them make
/// each change.
@MainActor
public final class SettingsModel: ObservableObject {
    public let texts: Texts
    /// Every system, each kind's together.
    @Published public private(set) var items: [Item] = []
    /// The version of each subsystem that said it, and its update.
    @Published public private(set) var updates: [Update] = []
    /// Every subsystem said what it has.
    @Published public private(set) var known = false
    /// What keeps the list from being whole, or nil.
    @Published public private(set) var notice: String?
    /// Why the last change was not made, or nil.
    @Published public private(set) var refused: String?
    /// How many changes were refused: a row shows again what it has when this moves.
    @Published public private(set) var refusals = 0
    /// The systems that are being installed, or were not because of what each says.
    @Published public private(set) var coming: [Installation] = []
    /// The systems for which something is done that nothing else can be asked meanwhile: they are started or
    /// shut down, removed, moved, or written to a file.
    @Published public private(set) var busy: Set<Item.ID> = []
    @Published public private(set) var removed: Set<Item.ID> = []

    private let guides: Guides
    private var isGuided = false

    private struct Source {
        let kind: Kind
        let subsystem: Subsystem
        var following: Task<Void, Never>?
        var report: Report?
        var missing: String?
        var update: Update
    }

    private var sources: [Source]

    public init(
        texts: Texts, subsystems: [(Kind, Subsystem)],
        size: @escaping (Int64) -> String = { ByteCountFormatter.string(fromByteCount: $0, countStyle: .file) }
    ) {
        self.texts = texts
        guides = Guides(texts: texts, size: size)
        sources = subsystems.map { Source(kind: $0.0, subsystem: $0.1, update: Update(kind: $0.0)) }
    }

    /// Follows each subsystem whose program does not run.
    public func follow() {
        for index in sources.indices where sources[index].following == nil {
            let subsystem = sources[index].subsystem
            sources[index].following = Task { [weak self] in
                var missing: String?
                do {
                    for try await line in subsystem.follow() {
                        self?.told(index, line)
                    }
                } catch {
                    missing = (error as? Failure)?.why ?? error.localizedDescription
                }
                // One that `rest` let go of is not this subsystem's any more.
                if !Task.isCancelled { self?.ended(index, missing) }
            }
        }
    }

    /// Lets go of the programs, for a window nobody sees.
    public func rest() {
        for index in sources.indices {
            sources[index].following?.cancel()
            sources[index].following = nil
        }
    }

    private func told(_ index: Int, _ line: String) {
        // A line that is no report changes nothing of what is shown.
        guard !Task.isCancelled, let report = Report.parse(line) else { return }
        sources[index].report = report
        sources[index].update.told(report)
        sources[index].missing = nil
        show()
    }

    private func ended(_ index: Int, _ missing: String?) {
        sources[index].following = nil
        sources[index].missing = missing
        show()
    }

    private func show() {
        items = sources.flatMap { source in
            (source.report?.instances ?? []).map { Item(kind: source.kind, instance: $0) }
        }
        // One that is there already is let go of, whether or not its program ended yet.
        coming.removeAll { one in items.contains { $0.id == Item.ID(kind: one.kind, id: one.offered.id) } }
        updates = sources.filter { $0.report != nil }.map(\.update)
        known = sources.allSatisfy { $0.report != nil }
        if let missing = sources.lazy.compactMap(\.missing).first {
            notice = texts.fill("Notice", texts["Missing_Title"], missing)
        } else if sources.contains(where: { $0.report?.unreachable == true }) {
            notice = texts["Unreachable_Text"]
        } else {
            notice = nil
        }
    }

    public func item(_ id: Item.ID?) -> Item? { items.first { $0.id == id } }

    /// Whether it is known that nothing is installed.
    public var isEmpty: Bool { known && items.isEmpty && coming.isEmpty }

    /// Another system can be installed, one at a time.
    public var canInstall: Bool { offering != nil && !coming.contains { $0.isInstalling } }

    private var offering: Source? { sources.first { !($0.report?.offered ?? []).isEmpty } }

    /// The guide that opens by itself now, or nil: DSX's for who has no system, and never twice.
    public func firstGuide() -> SetupGuide? {
        guard !isGuided, isEmpty, offering?.report?.guided == false else { return nil }
        return guideAgain()
    }

    /// DSX's guide, as often as the user asks for it.
    public func guideAgain() -> SetupGuide {
        isGuided = true
        return guides.ofDsx(
            system: { [weak self] in self?.newSystem(in: $0) },
            left: { [weak self] in
                guard let subsystem = self?.offering?.subsystem else { return }
                Task { _ = try? await subsystem.run(["guided"]) }
            })
    }

    /// The guide that opens as a system is opened for the first time, or nil.
    public func firstGuide(of item: Item) -> SetupGuide? {
        item.instance.guided == false ? guideAgain(of: item) : nil
    }

    public func guideAgain(of item: Item) -> SetupGuide? {
        guard let source = source(of: item) else { return nil }
        return guides.of(item.instance, suggested: source.report?.offeredUser ?? "", subsystem: source.subsystem)
    }

    /// The guide that installs another system, or nil when there is none to install.
    public func newSystem(in folder: String? = nil) -> SetupGuide? {
        guard canInstall, let source = offering, let offers = source.report?.offered else { return nil }
        return guides.ofNew(offers, suggested: source.report?.offeredUser ?? "", subsystem: source.subsystem) {
            [weak self] offer, tell in
            try await self?.install(offer, of: source.kind, in: folder, tell)
        }
    }

    private func source(of item: Item) -> Source? { sources.first { $0.kind == item.kind } }

    private func install(
        _ offer: Offered, of kind: Kind, in folder: String?, _ tell: @escaping GuideTask.Tell
    ) async throws {
        guard let source = sources.first(where: { $0.kind == kind }) else { return }
        if coming.contains(where: { $0.isInstalling }) { throw Failure(texts["Install_Busy"]) }
        coming.removeAll { $0.offered.id == offer.id }
        let installation = Installation(
            kind: kind, offered: offer, folder: folder, subsystem: source.subsystem, texts: texts)
        coming.append(installation)
        defer {
            // One that failed stays with its reason, until the user tries again or closes it.
            if installation.hasFailed { objectWillChange.send() } else { forget(installation) }
        }
        try await installation.run(tell)
    }

    /// Tries again, where it was to be.
    public func installAgain(_ installation: Installation) async {
        try? await install(installation.offered, of: installation.kind, in: installation.folder) { _ in }
    }

    /// Takes one that is not being installed any more out of the list.
    public func forget(_ installation: Installation) {
        coming.removeAll { $0 === installation }
    }

    /// Does something that takes a while, with everything else of the system waiting.
    private func whileBusy(_ item: Item, _ work: () async -> Void) async {
        guard !busy.contains(item.id) else { return }
        busy.insert(item.id)
        await work()
        busy.remove(item.id)
    }

    /// Starts it, after shutting down one that runs.
    public func start(_ item: Item) async {
        await whileBusy(item) {
            if item.instance.state != "stopped" {
                guard await change(item, ["stop", item.instance.id]) else { return }
            }
            await change(item, ["start", item.instance.id])
        }
    }

    public func stop(_ item: Item) async {
        await whileBusy(item) { await change(item, ["stop", item.instance.id]) }
    }

    /// Removes it with its files. The user was asked before.
    public func remove(_ item: Item) async {
        await whileBusy(item) {
            removed.insert(item.id)
            await change(item, ["remove", item.instance.id])
            removed.remove(item.id)
        }
    }

    /// Takes its files to a folder of its own in `folder`.
    public func move(_ item: Item, to folder: String) async {
        await whileBusy(item) {
            await change(item, ["move", item.instance.id, item.instance.place(in: folder)])
        }
    }

    public func backUp(_ item: Item, to file: String) async {
        await whileBusy(item) { await change(item, item.instance.backUp(to: file)) }
    }

    /// Gives its files the limit that was typed; none for an empty one.
    public func limit(_ item: Item, to typed: String) async {
        let typed = typed.trimmingCharacters(in: .whitespaces)
        if typed != item.instance.limitText {
            await change(item, ["limit", item.instance.id, typed.isEmpty ? "none" : typed])
        }
    }

    /// What it takes of this computer now, or nil when its program does not say.
    public func usage(of item: Item) async -> Usage? {
        guard let source = source(of: item) else { return nil }
        do {
            return try await Usage.parse(source.subsystem.run(["status", item.instance.id, "--json"]))
        } catch {
            refuse(Failure.why(error))
            return nil
        }
    }

    /// The version of the kernel it runs on; empty when its program does not say.
    public func kernel(of item: Item) async -> String {
        let printed = try? await source(of: item)?.subsystem.run(["--version"])
        let says = "kernel "
        let line = (printed ?? "").split(separator: "\n").first { $0.hasPrefix(says) }
        return line.map { String($0.dropFirst(says.count)) } ?? ""
    }

    public func makeDefault(_ item: Item) async {
        await change(item, item.instance.makeDefault())
    }

    public func setUpUser(of item: Item) async {
        await change(item, item.instance.setUpUser())
    }

    public func turn(_ setting: Setting, of item: Item, _ on: Bool) async {
        await change(item, item.instance.turn(setting, on))
    }

    public func set(_ setting: Setting, of item: Item, to typed: String) async {
        if let words = item.instance.set(setting, to: typed) {
            await change(item, words)
        }
    }

    public func open(_ port: GuestPort, of item: Item, _ on: Bool) async {
        await change(item, item.instance.open(port, on))
    }

    public func move(_ port: GuestPort, of item: Item, to typed: String) async {
        guard let number = Instance.number(typed) else {
            refuse(texts["Port_Invalid"])
            return
        }
        if number != port.hostPort {
            await change(item, item.instance.move(port, to: number))
        }
    }

    public func share(_ what: String, with item: Item, _ on: Bool) async {
        await change(item, item.instance.share(what, on))
    }

    public func detach(_ disk: AttachedDisk, from item: Item) async {
        await change(item, disk.detach)
    }

    public func feature(_ name: String, of item: Item, adds: Bool) async {
        await change(item, item.instance.feature(name, adds: adds))
    }

    public func desktop(_ desktop: Desktop, of item: Item, adds: Bool) async {
        await change(item, item.instance.desktop(desktop, adds: adds))
    }

    public func useOffline(_ on: Bool, of item: Item) async {
        await change(item, item.instance.useOffline(on))
    }

    public func removeUnchosen(of item: Item) async {
        await change(item, item.instance.removeUnchosen())
    }

    /// Does what the button of a subsystem's version says.
    public func update(_ kind: Kind) async {
        guard let index = sources.firstIndex(where: { $0.kind == kind }),
            let words = sources[index].update.press()
        else { return }
        show()
        do {
            let printed = try await sources[index].subsystem.run(words)
            sources[index].update.done(.success(printed))
        } catch {
            let failure = error as? Failure ?? Failure(error.localizedDescription)
            sources[index].update.done(.failure(failure))
        }
        show()
    }

    /// Has the system's program make a change, which it tells as any other. Whether it was made.
    @discardableResult
    private func change(_ item: Item, _ words: [String]) async -> Bool {
        guard let source = source(of: item) else { return false }
        do {
            try await source.subsystem.run(words)
            refused = nil
            return true
        } catch {
            refuse(Failure.why(error))
            return false
        }
    }

    private func refuse(_ why: String) {
        refused = texts.fill("Notice", texts["Error_Title"], why)
        refusals += 1
    }
}
