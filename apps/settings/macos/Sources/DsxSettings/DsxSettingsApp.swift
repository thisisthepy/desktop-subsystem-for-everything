import AppKit
import DsxSettingsCore
import SwiftUI

/// DSX Settings for macOS, in the style of System Settings.
@main
@MainActor
struct DsxSettingsApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    @StateObject private var model: SettingsModel

    init() {
        // `dsl --state <folder> settings` opens the app on that state. AppKit would take the
        // words for documents to open.
        UserDefaults.standard.register(defaults: ["NSTreatUnknownArgumentsAsOpen": "NO"])
        let words = CommandLine.arguments
        let state = words.firstIndex(of: "--state").flatMap { at in
            words.indices.contains(at + 1) ? words[at + 1] : nil
        }
        if state == nil { DsxSettingsApp.showTheOneThatRuns() }
        // The subsystems' programs are in the folder this app is in.
        let folder = Bundle.main.bundleURL.deletingLastPathComponent()
        let resources = Bundle.main.resourceURL ?? Bundle.main.bundleURL
        let texts = Texts(
            folder: resources.appendingPathComponent("texts"),
            language: Texts.resolve(Locale.preferredLanguages))
        _model = StateObject(wrappedValue: SettingsModel(
            texts: texts,
            subsystems: Kind.all.map { kind in
                (kind, SubsystemProgram(folder: folder, kind: kind, state: state))
            }))
    }

    /// `dsl settings` starts the app's program itself, so a second one gives way here.
    private static func showTheOneThatRuns() {
        guard let own = Bundle.main.bundleIdentifier else { return }
        let running = NSRunningApplication.runningApplications(withBundleIdentifier: own)
        let me = ProcessInfo.processInfo.processIdentifier
        if let other = running.first(where: { $0.processIdentifier != me }) {
            other.activate(options: [.activateAllWindows, .activateIgnoringOtherApps])
            exit(0)
        }
    }

    var body: some Scene {
        Window(model.texts["App_Title"], id: "settings") {
            SettingsWindow()
                .environmentObject(model)
                .frame(minWidth: 780, minHeight: 480)
        }
        .defaultSize(width: 1040, height: 720)
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) {
        // A program started from a terminal does not come to the front by itself.
        NSApp.activate(ignoringOtherApps: true)
    }

    /// Nothing of the app stays when its window closes.
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
}
