import AppKit
import DsxSettingsCore
import SwiftUI

/// The installed systems, and the settings of the one that is open.
struct SettingsWindow: View {
    @EnvironmentObject private var model: SettingsModel
    @State private var opened: Item.ID?
    @State private var guide: SetupGuide?

    private var shown: Item? { model.item(opened) }

    var body: some View {
        VStack(spacing: 0) {
            if let notice = model.notice { Banner(text: notice) }
            if let refused = model.refused { Banner(text: refused) }
            if let item = shown {
                InstanceWindow(item: item, back: { opened = nil }, show: { guide = $0 })
                    // Nothing of the one before stays.
                    .id(item.id)
            } else {
                SystemsPage(open: open, show: { guide = $0 })
            }
        }
        .sheet(item: $guide) { GuideSheet(guide: $0) }
        .onAppear { model.follow() }
        // Whoever has no system yet is shown what there is, once. The first settings of DSX open here.
        .onChange(of: model.isEmpty) { if $0, guide == nil { guide = model.firstGuide() } }
        // Nothing is followed for a window in the Dock. A program that ended, as an update ends
        // it, is started again when the user comes back to the app.
        .onReceive(told(NSWindow.didMiniaturizeNotification)) { _ in model.rest() }
        .onReceive(told(NSWindow.didDeminiaturizeNotification)) { _ in model.follow() }
        .onReceive(told(NSApplication.didBecomeActiveNotification)) { _ in
            if NSApp.windows.contains(where: { $0.isVisible && !$0.isMiniaturized }) { model.follow() }
        }
    }

    /// Opens the settings of a system, and its first settings with them the first time.
    private func open(_ item: Item) {
        opened = item.id
        guide = model.firstGuide(of: item)
    }

    private func told(_ name: Notification.Name) -> NotificationCenter.Publisher {
        NotificationCenter.default.publisher(for: name)
    }
}

/// Every installed system, each with how it is, and below them what can be installed.
private struct SystemsPage: View {
    @EnvironmentObject private var model: SettingsModel
    let open: (Item) -> Void
    let show: (SetupGuide?) -> Void

    var body: some View {
        let texts = model.texts
        Form {
            Section(texts["List_Title"]) {
                if model.isEmpty { Words(texts["List_Empty"]).foregroundStyle(.secondary) }
                ForEach(model.items) { ItemRow(item: $0, open: open) }
                ForEach(model.coming) { ComingRow(installation: $0) }
            }
            Section(texts["List_Install"]) {
                HStack {
                    RowLabel(title: "DSL", detail: texts["About_dsl"])
                    Spacer()
                    Button(texts["Install"]) { show(model.newSystem()) }
                        .disabled(!model.canInstall)
                        .accessibilityLabel(texts.fill("Item_Name", texts["Install"], "DSL"))
                }
                // There is an installer of neither for macOS, so there is nothing to press.
                ForEach(KernelKind.all, id: \.tag) { kind in
                    RowLabel(title: kind.name, detail: texts["About_\(kind.tag)"] + "\n" + texts["Kernel_None"])
                }
                LinkRow(title: texts["Guide_Again"], detail: texts["Guide_AgainDsx"]) { show(model.guideAgain()) }
            }
            Section(texts["Page_Updates"]) {
                ForEach(model.updates, id: \.kind) { UpdateRow(update: $0) }
            }
        }
        .formStyle(.grouped)
        .navigationTitle(texts["App_Title"])
    }
}

private struct ItemRow: View {
    @EnvironmentObject private var model: SettingsModel
    let item: Item
    let open: (Item) -> Void
    @State private var asks = false

    var body: some View {
        let texts = model.texts
        let instance = item.instance
        let kind = texts["Kind_\(item.kind.tag)"]
        let state = model.removed.contains(item.id) ? texts["Removing"] : instance.stateText(texts)
        HStack {
            Button {
                open(item)
            } label: {
                HStack {
                    RowLabel(title: instance.name, detail: instance.problem.isEmpty ? kind : kind + "\n" + instance.problem)
                    Spacer()
                    Text(state).foregroundStyle(.secondary)
                    Image(systemName: "chevron.right").foregroundStyle(.tertiary).accessibilityHidden(true)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel(texts.fill("Item_Name", instance.name, state))
            .accessibilityHint(kind)
            Button {
                asks = true
            } label: {
                Image(systemName: "trash")
            }
            .buttonStyle(.borderless)
            .disabled(model.busy.contains(item.id))
            .help(texts["Remove"])
            .accessibilityLabel(texts.fill("Item_Name", texts["Remove"], instance.name))
        }
        .alert(texts.fill("Remove_Title", instance.name), isPresented: $asks) {
            Button(texts["Remove_Do"], role: .destructive) { Task { await model.remove(item) } }
            Button(texts["Cancel"], role: .cancel) {}
        } message: {
            Text(texts["Remove_Text"])
        }
    }
}

/// A system that is being installed, or was not.
private struct ComingRow: View {
    @EnvironmentObject private var model: SettingsModel
    @ObservedObject var installation: Installation

    var body: some View {
        let texts = model.texts
        let name = installation.offered.name
        HStack {
            VStack(alignment: .leading, spacing: 4) {
                RowLabel(title: name, detail: installation.text)
                if installation.isInstalling {
                    ProgressView(value: installation.progress)
                        .progressViewStyle(.linear)
                        .accessibilityLabel(name)
                    Words(texts["Install_Closing"]).font(.callout).foregroundStyle(.secondary)
                }
            }
            Spacer()
            if installation.isInstalling {
                Button(texts["Cancel"]) { installation.cancel() }
                    .disabled(!installation.canCancel)
                    .accessibilityLabel(texts.fill("Item_Name", texts["Cancel"], name))
            } else if installation.hasFailed {
                Button(texts["Guide_Retry"]) { Task { await model.installAgain(installation) } }
                    .accessibilityLabel(texts.fill("Item_Name", texts["Guide_Retry"], name))
                Button(texts["Close"]) { model.forget(installation) }
                    .accessibilityLabel(texts.fill("Item_Name", texts["Close"], name))
            }
        }
    }
}

/// A subsystem's version, and the button that updates it.
struct UpdateRow: View {
    @EnvironmentObject private var model: SettingsModel
    let update: Update

    var body: some View {
        let texts = model.texts
        let text = update.text(texts)
        let button = update.button(texts)
        HStack {
            RowLabel(title: update.title, detail: text)
            Spacer()
            Button(button) { Task { await model.update(update.kind) } }
                .disabled(update.isBusy)
                .accessibilityLabel(texts.fill("Item_Name", button, update.title))
        }
        // The focus stays on the button, so VoiceOver is told.
        .onChange(of: text) { if !$0.isEmpty { say($0) } }
    }
}

/// A row's title with the line that explains it below, as System Settings shows them.
struct RowLabel: View {
    let title: String
    var detail = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(verbatim: title)
            if !detail.isEmpty { Words(detail).font(.callout).foregroundStyle(.secondary) }
        }
    }
}

/// A row that opens something. VoiceOver reads it as a button with its title, and the line below as its hint.
struct LinkRow: View {
    let title: String
    var detail = ""
    let run: () -> Void

    var body: some View {
        Button(action: run) {
            HStack {
                RowLabel(title: title, detail: detail)
                Spacer()
                Image(systemName: "chevron.right").foregroundStyle(.tertiary).accessibilityHidden(true)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(title)
        .accessibilityHint(detail)
    }
}

/// A text whose Korean words stay whole on screen; VoiceOver reads it as it is.
struct Words: View {
    private let text: String

    init(_ text: String) { self.text = text }

    var body: some View {
        Text(verbatim: Texts.keepWords(text))
            .fixedSize(horizontal: false, vertical: true)
            .accessibilityLabel(Text(verbatim: text))
    }
}

/// Something that went wrong. It takes no focus, so VoiceOver is told of it.
struct Banner: View {
    let text: String

    var body: some View {
        Label {
            Words(text)
        } icon: {
            Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.orange)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(12)
        .background(.quaternary)
        .accessibilityElement(children: .combine)
        .onAppear { say(text) }
        .onChange(of: text) { say($0) }
    }
}

/// Has VoiceOver say something that took no focus.
@MainActor
func say(_ words: String) {
    let element: NSResponder = NSApp.mainWindow ?? NSApp
    NSAccessibility.post(
        element: element, notification: .announcementRequested,
        userInfo: [
            .announcement: words,
            .priority: NSAccessibilityPriorityLevel.high.rawValue,
        ])
}
