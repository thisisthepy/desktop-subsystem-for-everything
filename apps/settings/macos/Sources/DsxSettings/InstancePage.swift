import AppKit
import DsxSettingsCore
import SwiftUI

/// The pages of a system, in the order the sidebar lists them.
private enum SystemPage: String, CaseIterable, Identifiable {
    case general, desktops, user, folders, network, features, storage, memory, updates, about

    var id: String { rawValue }

    var title: String {
        switch self {
        case .general: return "Page_General"
        case .desktops: return "Desktops_Title"
        case .user: return "Page_User"
        case .folders: return "Folders_Title"
        case .network: return "Page_Network"
        case .features: return "Features_Title"
        case .storage: return "Page_Storage"
        case .memory: return "Page_Memory"
        case .updates: return "Page_Updates"
        case .about: return "Page_About"
        }
    }

    /// The SF Symbol and the tile's colour, as System Settings shows each pane.
    var symbol: (String, Color) {
        switch self {
        case .general: return ("gearshape", .gray)
        case .desktops: return ("display", .blue)
        case .user: return ("person.fill", .teal)
        case .folders: return ("folder.fill", .blue)
        case .network: return ("network", .blue)
        case .features: return ("square.grid.2x2", .indigo)
        case .storage: return ("internaldrive", .gray)
        case .memory: return ("memorychip", .green)
        case .updates: return ("arrow.triangle.2.circlepath", .gray)
        case .about: return ("info.circle", .gray)
        }
    }

    /// Whether it has anything for this system.
    func isShown(for instance: Instance) -> Bool {
        switch self {
        case .desktops: return !(instance.desktops ?? []).isEmpty
        case .features: return instance.features != nil || !instance.gpuOptions.isEmpty
        default: return true
        }
    }
}

/// The settings of one system: its pages in the sidebar, and the chosen one beside them.
struct InstanceWindow: View {
    @EnvironmentObject private var model: SettingsModel
    let item: Item
    let back: () -> Void
    let show: (SetupGuide?) -> Void
    @State private var page: SystemPage? = .general

    var body: some View {
        let texts = model.texts
        let shown = page ?? .general
        NavigationSplitView {
            List(selection: $page) {
                Section(item.instance.name) {
                    ForEach(SystemPage.allCases.filter { $0 != .about && $0.isShown(for: item.instance) }) { label($0) }
                }
                Section { label(.about) }
            }
            .listStyle(.sidebar)
            .navigationSplitViewColumnWidth(min: 224, ideal: 224, max: 300)
        } detail: {
            Form { content(shown) }
                .formStyle(.grouped)
                .navigationTitle(texts[shown.title])
                .navigationSubtitle(item.instance.name)
        }
        .toolbar {
            ToolbarItem(placement: .navigation) {
                Button(action: back) { Image(systemName: "chevron.left") }
                    .help(texts["List_Title"])
                    .accessibilityLabel(texts["Back"])
                    .keyboardShortcut("[", modifiers: .command)
            }
        }
    }

    private func label(_ page: SystemPage) -> some View {
        Label {
            Text(model.texts[page.title])
        } icon: {
            Image(systemName: page.symbol.0)
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(.white)
                .frame(width: 20, height: 20)
                .background(RoundedRectangle(cornerRadius: 5, style: .continuous).fill(page.symbol.1.gradient))
        }
        .tag(page)
    }

    @ViewBuilder private func content(_ page: SystemPage) -> some View {
        switch page {
        case .general: GeneralPage(item: item, show: show)
        case .desktops: DesktopsPage(item: item)
        case .user: UserPage(item: item)
        case .folders: FoldersPage(item: item)
        case .network: NetworkPage(item: item)
        case .features:
            if !item.instance.gpuOptions.isEmpty {
                Section {
                    OptionRows(item: item, options: item.instance.gpuOptions)
                } header: {
                    Heading(title: model.texts["Gpu_Title"], text: model.texts["Gpu_Text"])
                }
            }
            if let features = item.instance.features { FeatureSections(item: item, features: features) }
        case .storage: StoragePage(item: item)
        case .memory: MemoryPage(item: item)
        case .updates: UpdatesPage(item: item)
        case .about: AboutPage(item: item)
        }
    }
}

/// How the system is, its start and its end, and what it does as it starts.
private struct GeneralPage: View {
    @EnvironmentObject private var model: SettingsModel
    let item: Item
    let show: (SetupGuide?) -> Void
    @State private var asks = false

    var body: some View {
        let texts = model.texts
        let instance = item.instance
        let isStopped = instance.state == "stopped"
        let moves = model.busy.contains(item.id) || ["starting", "stopping"].contains(instance.state)
        Section {
            if !instance.problem.isEmpty {
                Words(texts.fill("Notice", texts["Problem_Title"], instance.problem)).foregroundStyle(.orange)
            }
            HStack {
                RowLabel(title: texts["State_Title"], detail: texts["State_Text"])
                Spacer()
                if moves { ProgressView().controlSize(.small).accessibilityLabel(texts["State_Title"]) }
                Text(instance.stateText(texts)).foregroundStyle(.secondary)
                Button(texts[isStopped ? "Start" : "Restart"]) {
                    if isStopped { start() } else { asks = true }
                }
                .disabled(moves)
                .alert(texts.fill("Restart_Title", instance.name), isPresented: $asks) {
                    Button(texts["Restart"], role: .destructive) { start() }
                    Button(texts["Cancel"], role: .cancel) {}
                } message: {
                    Text(texts["Restart_Text"])
                }
                Button(texts["Stop"]) { Task { await model.stop(item) } }
                    .disabled(moves || isStopped)
            }
            HStack {
                RowLabel(title: texts["Default_Title"], detail: texts["Default_Text"])
                Spacer()
                // Another one is made the default there, so this one is never turned off.
                Switch(texts["Default_Title"], on: instance.default) { _ in await model.makeDefault(item) }
                    .labelsHidden()
                    .disabled(instance.default)
            }
        }
        Section {
            OptionRows(item: item, options: instance.generalOptions)
        } header: {
            Heading(title: texts["Options_Title"], text: texts["Options_Text"])
        }
        Section(texts["Guide_Section"]) {
            LinkRow(title: texts["Guide_Again"], detail: texts["Guide_AgainText"]) { show(model.guideAgain(of: item)) }
        }
    }

    private func start() {
        Task { await model.start(item) }
    }
}

private struct DesktopsPage: View {
    @EnvironmentObject private var model: SettingsModel
    let item: Item

    var body: some View {
        Section {
            ForEach(item.instance.desktops ?? [], id: \.id) { DesktopRow(item: item, desktop: $0) }
        } header: {
            Words(model.texts["Desktops_Text"]).font(.callout).foregroundStyle(.secondary)
        }
    }
}

private struct UserPage: View {
    @EnvironmentObject private var model: SettingsModel
    let item: Item

    var body: some View {
        Section {
            OptionRows(item: item, options: item.instance.userOptions)
        } header: {
            Words(model.texts["User_Text"]).font(.callout).foregroundStyle(.secondary)
        }
    }
}

private struct FoldersPage: View {
    @EnvironmentObject private var model: SettingsModel
    let item: Item

    var body: some View {
        let texts = model.texts
        Section {
            ForEach(item.instance.shares, id: \.name) { ShareRow(item: item, share: $0) }
            ForEach(item.instance.folders, id: \.self) { FolderRow(item: item, folder: $0) }
            Button(texts["Folder_Add"] + "…") {
                pickFolder(texts["Folder_Add"]) { folder in Task { await model.share(folder, with: item, true) } }
            }
        } header: {
            Words(texts["Folders_Text"]).font(.callout).foregroundStyle(.secondary)
        }
    }
}

private struct NetworkPage: View {
    @EnvironmentObject private var model: SettingsModel
    let item: Item

    var body: some View {
        let texts = model.texts
        Section {
            if item.instance.ports.isEmpty { Words(texts["Ports_Empty"]).foregroundStyle(.secondary) }
            ForEach(item.instance.ports, id: \.word) { PortRow(item: item, port: $0) }
        } header: {
            Heading(title: texts["Ports_Title"], text: texts["Ports_Text"])
        }
        Section {
            OptionRows(item: item, options: item.instance.networkOptions)
        } header: {
            Heading(title: texts["Network_Title"], text: texts["Options_Text"])
        }
    }
}

/// Asks the user for a folder.
@MainActor
func pickFolder(_ message: String, _ picked: @escaping @MainActor (String) -> Void) {
    let panel = NSOpenPanel()
    panel.canChooseFiles = false
    panel.canChooseDirectories = true
    panel.canCreateDirectories = true
    panel.message = message
    panel.begin { answer in
        guard answer == .OK, let folder = panel.url else { return }
        Task { @MainActor in picked(folder.path) }
    }
}

/// Asks what a system takes as the page opens, as the system starts or stops, and when the user asks again:
/// nothing tells how much a running program takes at each change.
private struct Asks: ViewModifier {
    @EnvironmentObject private var model: SettingsModel
    let item: Item
    let again: Int
    @Binding var usage: Usage?

    private struct When: Equatable {
        let state: String
        let again: Int
    }

    func body(content: Content) -> some View {
        content.task(id: When(state: item.instance.state, again: again)) {
            if let answer = await model.usage(of: item), !Task.isCancelled { usage = answer }
        }
    }
}

/// Where the files of the system are, how much they take, and the most they may.
private struct StoragePage: View {
    private enum Question: Identifiable {
        case move(String), backUp(String)
        var id: String {
            switch self {
            case .move(let folder): return "move " + folder
            case .backUp(let file): return "back up " + file
            }
        }
    }

    @EnvironmentObject private var model: SettingsModel
    let item: Item
    @State private var usage: Usage?
    @State private var again = 0
    @State private var typed = ""
    @State private var question: Question?
    @FocusState private var typing: Bool

    var body: some View {
        let texts = model.texts
        let instance = item.instance
        let isBusy = model.busy.contains(item.id)
        Section {
            HStack {
                RowLabel(title: texts["Storage_Disk"], detail: texts["Storage_DiskText"])
                Spacer()
                Text(usage.map { sizeText($0.disk) } ?? "").foregroundStyle(.secondary)
            }
            ForEach(usage?.desktops ?? [], id: \.name) { part in
                LabeledContent(part.name, value: sizeText(part.disk))
            }
            Button(texts["Usage_Refresh"]) { again += 1 }
                .modifier(Asks(item: item, again: again, usage: $usage))
        }
        Section(texts["Storage_Files"]) {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text(texts["Storage_Location"])
                    Text(verbatim: instance.location ?? "")
                        .font(.callout).foregroundStyle(.secondary).textSelection(.enabled)
                }
                Spacer()
                Button(texts["Storage_Move"] + "…") {
                    pickFolder(texts["Storage_Move"]) { question = .move($0) }
                }
                .disabled(isBusy)
            }
            HStack {
                RowLabel(title: texts["Storage_Limit"], detail: texts["Storage_LimitText"])
                Spacer()
                TextField(texts["Storage_Limit"], text: $typed)
                    .labelsHidden()
                    .textFieldStyle(.roundedBorder)
                    .multilineTextAlignment(.trailing)
                    .frame(width: 100)
                    .focused($typing)
                    .onSubmit { limit() }
                    .onChange(of: typing) { if !$0 { limit() } }
            }
            .onAppear { typed = instance.limitText }
            .onChange(of: instance.limitText) { typed = $0 }
            .onChange(of: model.refusals) { _ in typed = instance.limitText }
            HStack {
                RowLabel(title: texts["Backup_Title"], detail: texts["Backup_Text"])
                Spacer()
                if isBusy { ProgressView().controlSize(.small).accessibilityLabel(texts["Backup_Title"]) }
                Button(texts["Backup_Do"] + "…") { pickFile() }.disabled(isBusy)
            }
            .alert(item: $question) { asked in
                switch asked {
                case .move(let folder):
                    return ask(
                        texts["Move_Title"], texts.fill("Move_Text", instance.place(in: folder)), texts["Storage_Move"]
                    ) { await model.move(item, to: folder) }
                case .backUp(let file):
                    return ask(texts["Backup_Title"], texts["Backup_Stops"], texts["Backup_Do"]) {
                        await model.backUp(item, to: file)
                    }
                }
            }
        }
        if let disks = instance.disks, !disks.isEmpty {
            Section(texts["Storage_Attached"]) {
                ForEach(disks, id: \.disk) { disk in
                    let detach = texts["Storage_Detach"]
                    HStack {
                        RowLabel(title: disk.disk, detail: disk.place)
                        Spacer()
                        Button(detach) { Task { await model.detach(disk, from: item) } }
                            .accessibilityLabel(texts.fill("Item_Name", detach, disk.disk))
                    }
                }
            }
        }
    }

    private func ask(_ title: String, _ text: String, _ action: String, _ run: @escaping () async -> Void) -> Alert {
        Alert(
            title: Text(title), message: Text(text),
            primaryButton: .default(Text(action)) { Task { await run() } },
            secondaryButton: .cancel(Text(model.texts["Cancel"])))
    }

    private func limit() {
        let typed = self.typed
        Task { await model.limit(item, to: typed) }
    }

    private func pickFile() {
        let panel = NSSavePanel()
        panel.message = model.texts["Backup_Title"]
        panel.nameFieldStringValue = item.instance.id + ".tar.gz"
        panel.begin { answer in
            guard answer == .OK, let file = panel.url?.path else { return }
            Task { @MainActor in
                if item.instance.state == "stopped" {
                    await model.backUp(item, to: file)
                } else {
                    question = .backUp(file)
                }
            }
        }
    }
}

/// How much of this computer's memory the system uses.
private struct MemoryPage: View {
    @EnvironmentObject private var model: SettingsModel
    let item: Item
    @State private var usage: Usage?
    @State private var again = 0

    var body: some View {
        let texts = model.texts
        Section {
            if let memory = usage?.memory {
                LabeledContent(texts["Memory_Total"], value: text(memory.all))
            } else if usage != nil {
                Words(texts["Memory_Off"]).foregroundStyle(.secondary)
            }
            Button(texts["Usage_Refresh"]) { again += 1 }
                .modifier(Asks(item: item, again: again, usage: $usage))
        } header: {
            Words(texts["Memory_Text"]).font(.callout).foregroundStyle(.secondary)
        }
        if let memory = usage?.memory {
            Section(texts["Memory_ByOwner"]) {
                row("Memory_Private", detail: "Memory_PrivateText", memory.own)
                row("Memory_Shared", detail: "Memory_SharedText", memory.shared)
            }
            Section(texts["Memory_ByContent"]) {
                row("Memory_Anonymous", memory.anonymous)
                row("Memory_File", detail: "Memory_FileText", memory.file)
            }
        }
        if let desktops = usage?.desktops, !desktops.isEmpty {
            Section(texts["Usage_Desktops"]) {
                ForEach(desktops, id: \.name) { part in
                    LabeledContent(part.name, value: part.memory.map { text($0.all) } ?? texts["State_stopped"])
                }
            }
        }
    }

    private func text(_ kib: Int64) -> String {
        ByteCountFormatter.string(fromByteCount: kib << 10, countStyle: .memory)
    }

    private func row(_ title: String, detail: String? = nil, _ kib: Int64) -> some View {
        HStack {
            RowLabel(title: model.texts[title], detail: detail.map { model.texts[$0] } ?? "")
            Spacer()
            Text(text(kib)).foregroundStyle(.secondary)
        }
        .accessibilityElement(children: .combine)
    }
}

private struct UpdatesPage: View {
    @EnvironmentObject private var model: SettingsModel
    let item: Item

    var body: some View {
        Section {
            ForEach(model.updates.filter { $0.kind == item.kind }, id: \.kind) { UpdateRow(update: $0) }
        } header: {
            Words(model.texts["Updates_Text"]).font(.callout).foregroundStyle(.secondary)
        }
    }
}

/// What the system is, and the versions of what runs it.
private struct AboutPage: View {
    @EnvironmentObject private var model: SettingsModel
    let item: Item
    @State private var kernel = ""

    var body: some View {
        let texts = model.texts
        let own = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
        Section {
            LabeledContent("Desktop Subsystem for Everything", value: own ?? "")
            LabeledContent(texts["About_System"], value: item.instance.name)
            LabeledContent(texts["About_Version"], value: model.updates.first { $0.kind == item.kind }?.version ?? "")
            LabeledContent(texts["About_Kernel"], value: kernel)
                .task { kernel = await model.kernel(of: item) }
        }
    }
}

private struct OptionRows: View {
    @EnvironmentObject private var model: SettingsModel
    let item: Item
    let options: [Setting]

    var body: some View {
        ForEach(options, id: \.name) { setting in
            if setting.switch {
                Switch(setting.title(model.texts), on: setting.value == "on") {
                    await model.turn(setting, of: item, $0)
                }
            } else {
                TextRow(item: item, setting: setting)
            }
        }
    }
}

/// A desktop that a system has or can have.
private struct DesktopRow: View {
    @EnvironmentObject private var model: SettingsModel
    let item: Item
    let desktop: Desktop
    @State private var busy = false
    /// The user pressed the button once, and is told that its files are deleted.
    @State private var asked = false

    var body: some View {
        let texts = model.texts
        let asks = asked && desktop.deletesFiles
        let label = texts[desktop.added ? (asks ? "Desktop_Delete" : "Feature_Remove") : "Feature_Add"]
        HStack {
            VStack(alignment: .leading, spacing: 2) {
                Text(verbatim: desktop.name)
                Words(asks ? texts["Desktop_Deletes"] : desktop.text(texts))
                    .font(.callout).foregroundStyle(.secondary)
            }
            Spacer()
            Button(label) {
                if desktop.deletesFiles && !asked {
                    asked = true
                    return
                }
                (asked, busy) = (false, true)
                Task {
                    await model.desktop(desktop, of: item, adds: !desktop.added)
                    busy = false
                }
            }
            .accessibilityLabel(texts.fill("Item_Name", label, desktop.name))
        }
        // What comes may take a while.
        .disabled(busy)
    }
}

private func sizeText(_ bytes: Int64) -> String {
    ByteCountFormatter.string(fromByteCount: bytes, countStyle: .file)
}

/// The features of a system: those that are on this computer, or every one that a search finds.
private struct FeatureSections: View {
    /// How many rows are drawn at once, and more each time the user asks.
    private static let page = 100

    @EnvironmentObject private var model: SettingsModel
    let item: Item
    let features: Features
    @State private var search = ""
    @State private var most = FeatureSections.page
    @State private var busy = false

    var body: some View {
        let texts = model.texts
        let found = features.found(search)
        let shown = found.prefix(most)
        Section {
            OptionRows(item: item, options: features.options)
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text(texts["Offline_Title"])
                    Words(features.offline.text(texts, size: sizeText)).font(.callout).foregroundStyle(.secondary)
                }
                Spacer()
                Switch(texts["Offline_Title"], on: features.offline.on) { await model.useOffline($0, of: item) }
                    .labelsHidden()
            }
            LabeledContent(texts["Features_Always"], value: sizeText(features.always))
            LabeledContent(texts["Features_Shared"], value: sizeText(features.shared))
            if features.hasUnchosen {
                Button(texts["Features_RemoveUnchosen"]) {
                    busy = true
                    Task {
                        await model.removeUnchosen(of: item)
                        busy = false
                    }
                }
                .disabled(busy)
            }
        } header: {
            Heading(title: texts["Features_Title"], text: texts["Features_Text"])
        }
        Section {
            TextField(texts["Features_Search"], text: $search, prompt: Text(texts["Features_Search"]))
                .labelsHidden()
                .onChange(of: search) { _ in most = Self.page }
            if found.isEmpty && !search.isEmpty {
                Words(texts["Features_None"]).foregroundStyle(.secondary)
            }
            ForEach(shown, id: \.name) { FeatureRow(item: item, feature: $0) }
            if shown.count < found.count {
                Button(texts["Features_More"]) { most += Self.page }
            }
        } footer: {
            Words(texts.fill("Features_Count", String(shown.count), String(found.count)))
                .font(.callout).foregroundStyle(.secondary)
        }
    }
}

private struct FeatureRow: View {
    @EnvironmentObject private var model: SettingsModel
    let item: Item
    let feature: Feature
    @State private var busy = false

    var body: some View {
        let texts = model.texts
        HStack {
            VStack(alignment: .leading, spacing: 2) {
                Text(verbatim: feature.name)
                Words(feature.text(texts, date: Self.date)).font(.callout).foregroundStyle(.secondary)
            }
            Spacer()
            if feature.size > 0 {
                Text(verbatim: sizeText(feature.size)).foregroundStyle(.secondary)
            }
            if feature.offersAdd {
                button(texts["Feature_Add"], tip: texts.fill("Feature_Comes", sizeText(feature.comes)), adds: true)
            }
            if feature.offersRemove {
                button(texts["Feature_Remove"], tip: texts.fill("Feature_Frees", sizeText(feature.frees)), adds: false)
            }
        }
        // What comes may take a while.
        .disabled(busy)
    }

    private func button(_ label: String, tip: String, adds: Bool) -> some View {
        Button(label) {
            busy = true
            Task {
                await model.feature(feature.name, of: item, adds: adds)
                busy = false
            }
        }
        .help(tip)
        .accessibilityLabel(model.texts.fill("Item_Name", label, feature.name))
    }

    /// A day such as "2026-12-27" as the user's locale writes it.
    private static func date(_ day: String) -> String {
        let read = DateFormatter()
        read.locale = Locale(identifier: "en_US_POSIX")
        read.dateFormat = "yyyy-MM-dd"
        guard let date = read.date(from: day) else { return day }
        return DateFormatter.localizedString(from: date, dateStyle: .short, timeStyle: .none)
    }
}

private struct Heading: View {
    let title: String
    let text: String

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title).accessibilityAddTraits(.isHeader)
            Words(text)
                .font(.callout)
                .fontWeight(.regular)
                .foregroundStyle(.secondary)
        }
    }
}

/// A switch that shows `on`, asks for a change when the user turns it, and goes back when the
/// change was refused.
private struct Switch: View {
    @EnvironmentObject private var model: SettingsModel
    let name: String
    let on: Bool
    let turn: (Bool) async -> Void
    @State private var shown: Bool

    init(_ name: String, on: Bool, turn: @escaping (Bool) async -> Void) {
        self.name = name
        self.on = on
        self.turn = turn
        _shown = State(initialValue: on)
    }

    var body: some View {
        Toggle(name, isOn: Binding(get: { shown }, set: { new in
            shown = new
            Task { await turn(new) }
        }))
        .toggleStyle(.switch)
        .onChange(of: on) { shown = $0 }
        .onChange(of: model.refusals) { _ in shown = on }
    }
}

/// A setting that is typed.
private struct TextRow: View {
    @EnvironmentObject private var model: SettingsModel
    let item: Item
    let setting: Setting
    @State private var typed: String
    @FocusState private var typing: Bool

    init(item: Item, setting: Setting) {
        self.item = item
        self.setting = setting
        _typed = State(initialValue: setting.value)
    }

    var body: some View {
        TextField(setting.title(model.texts), text: $typed)
            .focused($typing)
            // The text counts once the user is done with it: at Return, or on leaving it.
            .onSubmit { set() }
            .onChange(of: typing) { if !$0 { set() } }
            .onChange(of: setting.value) { typed = $0 }
            .onChange(of: model.refusals) { _ in typed = setting.value }
        if setting.needsUser {
            HStack {
                Words(model.texts["User_None"]).font(.callout).foregroundStyle(.secondary)
                Spacer()
                Button(model.texts["User_SetUp"]) { Task { await model.setUpUser(of: item) } }
            }
        }
    }

    private func set() {
        let typed = self.typed
        Task { await model.set(setting, of: item, to: typed) }
    }
}

private struct PortRow: View {
    @EnvironmentObject private var model: SettingsModel
    let item: Item
    let port: GuestPort
    @State private var typed: String
    @FocusState private var typing: Bool

    init(item: Item, port: GuestPort) {
        self.item = item
        self.port = port
        _typed = State(initialValue: String(port.hostPort))
    }

    var body: some View {
        let texts = model.texts
        let title = port.title(texts)
        HStack {
            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                Words(port.text(texts)).font(.callout).foregroundStyle(.secondary)
                if let warning = port.warning(texts) {
                    Words(warning).font(.callout).foregroundStyle(.orange)
                }
            }
            Spacer()
            TextField(texts.fill("Item_Name", texts["Port_Host"], title), text: $typed)
                .labelsHidden()
                .textFieldStyle(.roundedBorder)
                .multilineTextAlignment(.trailing)
                .frame(width: 72)
                .help(texts["Port_Host"])
                .focused($typing)
                // The number counts once the user is done with it: at Return, or on leaving it.
                .onSubmit { move() }
                .onChange(of: typing) { if !$0 { move() } }
            Switch(title, on: port.open) { await model.open(port, of: item, $0) }
                .labelsHidden()
        }
        .disabled(!port.changeable)
        .onChange(of: port.hostPort) { typed = String($0) }
        .onChange(of: model.refusals) { _ in typed = String(port.hostPort) }
    }

    private func move() {
        let typed = self.typed
        Task { await model.move(port, of: item, to: typed) }
    }
}

private struct ShareRow: View {
    @EnvironmentObject private var model: SettingsModel
    let item: Item
    let share: Share

    var body: some View {
        Switch(model.texts["Share_\(share.name)"], on: share.on) {
            await model.share(share.name, with: item, $0)
        }
    }
}

private struct FolderRow: View {
    @EnvironmentObject private var model: SettingsModel
    let item: Item
    let folder: String

    var body: some View {
        let remove = model.texts["Folder_Remove"]
        HStack {
            Text(verbatim: folder).lineLimit(1).truncationMode(.middle).help(folder)
            Spacer()
            Button(remove) { Task { await model.share(folder, with: item, false) } }
                .accessibilityLabel(model.texts.fill("Item_Name", remove, folder))
        }
    }
}
