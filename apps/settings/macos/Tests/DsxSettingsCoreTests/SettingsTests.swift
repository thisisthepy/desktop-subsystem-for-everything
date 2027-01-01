import Combine
import XCTest

@testable import DsxSettingsCore

@MainActor
final class SettingsTests: XCTestCase {
    private nonisolated static let folder = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        .deletingLastPathComponent().appendingPathComponent("texts")

    private let texts = Texts(folder: SettingsTests.folder, language: "en")

    private static let two = """
        {"version":"0.1.0","unreachable":false,"instances":[\
        {"id":"ubuntu-24.04","name":"Ubuntu 24.04","sandbox":false,"default":true,"state":"running","problem":"",\
        "options":[{"name":"default-user","switch":false,"value":"ana","chosen":true},\
        {"name":"boot-command","switch":false,"value":"date","chosen":true},\
        {"name":"hosts-file","switch":true,"value":"on","chosen":false}],\
        "shares":[{"name":"Documents","on":true}],"folders":["/Users/me/work"],\
        "disks":[{"disk":"/dev/disk4","name":"sda","places":["/media/disk4p1"]},\
        {"disk":"/Users/me/a disk.img","name":"sdb","places":[]}],\
        "ports":[{"port":3000,"program":"node","listening":true,"open":true,"host_port":3000,\
        "taken":false,"changeable":true},\
        {"port":8000,"udp":true,"program":"","listening":false,"open":false,"host_port":9000,\
        "taken":true,"changeable":true}],\
        "desktops":[{"id":"zorin-18-core","name":"Zorin OS 18 Core","recommended":true,"added":true,"keeps_programs":false,"state":"stopped","problem":""},\
        {"id":"gnome","name":"GNOME","recommended":false,"added":false,"keeps_programs":true,"state":"","problem":""}],\
        "features":{"always":2097152,"shared":4096,\
        "options":[{"name":"unused-features","switch":true,"value":"on"},{"name":"days-once","switch":false,"value":"7"}],\
        "features":[{"name":"bash","state":"always","chosen":false,"size":0,"frees":0,"comes":0,"last_used":null},\
        {"name":"less","state":"as used","chosen":false,"size":65536,"frees":65536,"comes":131072,"last_used":"2026-12-27"},\
        {"name":"python3","state":"none","chosen":true,"size":0,"frees":0,"comes":4194304,"last_used":null}],\
        "offline":{"on":false,"here":3145728,"whole":8388608}}},\
        {"id":"zorin-18-core","name":"Zorin OS 18 Core","sandbox":true,"default":false,\
        "state":"stopped","problem":"","options":[],"shares":[],"folders":[],"ports":[]}]}
        """

    private func model(_ subsystem: FakeSubsystem) async -> SettingsModel {
        let model = SettingsModel(texts: texts, subsystems: [(Kind.all[0], subsystem)])
        let known = expectation(description: "the subsystem said what it has")
        let watch = model.$known.filter { $0 }.first().sink { _ in known.fulfill() }
        model.follow()
        await fulfillment(of: [known], timeout: 10)
        watch.cancel()
        return model
    }

    func test_x_fr20_two_distributions_are_two_entries_with_values_of_their_own() async {
        let model = await self.model(FakeSubsystem([Self.two]))
        XCTAssertEqual(model.items.map(\.instance.id), ["ubuntu-24.04", "zorin-18-core"])
        XCTAssertEqual(model.items[0].instance.stateText(texts), "Running")
        XCTAssertEqual(model.items[1].instance.stateText(texts), "Sandbox, Stopped")
        XCTAssertEqual(model.items[0].instance.ports.count, 2)
        XCTAssertTrue(model.items[1].instance.ports.isEmpty)
        XCTAssertNil(model.notice)
    }

    func test_x_fr39_a_desktop_is_under_its_distribution_and_says_whose_programs_it_has() async throws {
        let subsystem = FakeSubsystem([Self.two])
        let model = await self.model(subsystem)
        let ubuntu = model.items[0]
        // One that a program does not speak of has none.
        XCTAssertNil(model.items[1].instance.desktops)
        let desktops = try XCTUnwrap(ubuntu.instance.desktops)
        XCTAssertTrue(desktops[0].text(texts).hasPrefix("Stopped\nIt has its own files."))
        XCTAssertEqual(desktops[1].text(texts), "The programs you installed in this distribution stay available.")
        XCTAssertEqual(desktops.map(\.deletesFiles), [true, false])
        await model.desktop(desktops[1], of: ubuntu, adds: true)
        await model.desktop(desktops[0], of: ubuntu, adds: false)
        XCTAssertEqual(subsystem.asked, [
            ["desktop", "ubuntu-24.04", "add", "gnome"],
            ["desktop", "ubuntu-24.04", "remove", "zorin-18-core"],
        ])
    }

    func test_x_fr38_features_are_shown_found_added_and_removed() async throws {
        let subsystem = FakeSubsystem([Self.two])
        let model = await self.model(subsystem)
        let ubuntu = model.items[0]
        // One that was installed whole has none.
        XCTAssertNil(model.items[1].instance.features)
        let features = try XCTUnwrap(ubuntu.instance.features)
        XCTAssertEqual(features.found("").map(\.name), ["less"])
        XCTAssertEqual(features.found(" S").map(\.name), ["bash", "less"])
        XCTAssertTrue(features.hasUnchosen)
        XCTAssertEqual(features.all.map { $0.text(texts, date: { "<\($0)>" }) }, [
            "Always on this computer",
            "On this computer as far as it was used, Last used on <2026-12-27>",
            "Not on this computer, Chosen by you",
        ])
        XCTAssertEqual(features.all.map(\.offersAdd), [false, true, true])
        XCTAssertEqual(features.all.map(\.offersRemove), [false, true, false])
        await model.feature("python3", of: ubuntu, adds: true)
        await model.feature("less", of: ubuntu, adds: false)
        await model.removeUnchosen(of: ubuntu)
        await model.set(features.options[1], of: ubuntu, to: "3")
        XCTAssertEqual(subsystem.asked, [
            ["features", "ubuntu-24.04", "add", "python3"],
            ["features", "ubuntu-24.04", "remove", "less"],
            ["features", "ubuntu-24.04", "remove", "--unchosen"],
            ["option", "ubuntu-24.04", "days-once", "3"],
        ])
    }

    func test_x_fr37_how_much_is_to_come_is_shown_before_all_is_used_offline() async throws {
        let subsystem = FakeSubsystem([Self.two])
        let model = await self.model(subsystem)
        let ubuntu = model.items[0]
        var features = try XCTUnwrap(ubuntu.instance.features)
        func text() -> String { features.offline.text(texts, size: { "\($0 >> 20) MB" }) }
        XCTAssertTrue(text().hasPrefix("Downloads another 5 MB."))
        features.offline.on = true
        XCTAssertTrue(text().hasPrefix("3 MB of 8 MB are on this computer."))
        XCTAssertFalse(features.hasUnchosen)
        features.offline.here = features.offline.whole
        XCTAssertTrue(text().contains("(8 MB)"))
        await model.useOffline(true, of: ubuntu)
        XCTAssertEqual(subsystem.asked, [["option", "ubuntu-24.04", "offline", "on"]])
    }

    func test_l_fr10_l_fr19_a_setting_is_asked_of_its_distribution_alone() async {
        let subsystem = FakeSubsystem([Self.two])
        let model = await self.model(subsystem)
        let (ubuntu, zorin) = (model.items[0], model.items[1])
        XCTAssertEqual(model.items.map(\.instance.default), [true, false])
        await model.makeDefault(zorin)
        let options = ubuntu.instance.options
        XCTAssertEqual(options[0].title(texts), "Default user")
        await model.set(options[0], of: ubuntu, to: " bo ")
        await model.set(options[0], of: ubuntu, to: "ana")
        await model.set(options[0], of: ubuntu, to: "")
        // No command is a choice too.
        await model.set(options[1], of: ubuntu, to: "")
        await model.turn(options[2], of: ubuntu, false)
        XCTAssertEqual(subsystem.asked, [
            ["set-default", "zorin-18-core"],
            ["option", "ubuntu-24.04", "default-user", "bo"],
            ["option", "ubuntu-24.04", "default-user", "--reset"],
            ["option", "ubuntu-24.04", "boot-command", ""],
            ["option", "ubuntu-24.04", "hosts-file", "off"],
        ])
    }

    func test_l_fr11_a_distribution_without_a_default_user_offers_to_set_one_up() async {
        let subsystem = FakeSubsystem([Self.two])
        let model = await self.model(subsystem)
        let options = model.items[0].instance.options
        XCTAssertFalse(options[0].needsUser)
        var (user, command) = (options[0], options[1])
        user.value = ""
        command.value = ""
        XCTAssertTrue(user.needsUser)
        // An empty command is a choice, and no user.
        XCTAssertFalse(command.needsUser)
        await model.setUpUser(of: model.items[1])
        XCTAssertEqual(subsystem.asked, [["set-up-user", "zorin-18-core"]])
    }

    func test_l_fr20_a_ports_switch_and_number_are_asked_of_its_distribution() async {
        let subsystem = FakeSubsystem([Self.two])
        let model = await self.model(subsystem)
        let ubuntu = model.items[0]
        let (node, idle) = (ubuntu.instance.ports[0], ubuntu.instance.ports[1])
        await model.open(node, of: ubuntu, false)
        await model.move(node, of: ubuntu, to: " 3001 ")
        // A closed port stays closed, and the number it has already asks nothing.
        await model.move(idle, of: ubuntu, to: "9001")
        await model.move(idle, of: ubuntu, to: "9000")
        XCTAssertEqual(subsystem.asked, [
            ["port", "ubuntu-24.04", "3000", "off"],
            ["port", "ubuntu-24.04", "3000", "on", "3001"],
            ["port", "ubuntu-24.04", "8000/udp", "off", "9001"],
        ])
        XCTAssertEqual(model.refusals, 0)
        for typed in ["", "0", "65536", "80a", "+80", "-1"] {
            await model.move(node, of: ubuntu, to: typed)
        }
        XCTAssertEqual(subsystem.asked.count, 3)
        XCTAssertEqual(model.refusals, 6)
    }

    func test_l_fr20_a_row_says_who_listens_and_that_the_hosts_port_is_taken() throws {
        let ports = try XCTUnwrap(Report.parse(Self.two)).instances[0].ports
        XCTAssertEqual(ports[0].title(texts), "Port 3000 (TCP)")
        XCTAssertEqual(ports[1].title(texts), "Port 8000 (UDP)")
        XCTAssertEqual(ports[0].text(texts), "Used by node")
        XCTAssertNil(ports[0].warning(texts))
        XCTAssertEqual(ports[1].text(texts), "No server is using it now")
        XCTAssertTrue(try XCTUnwrap(ports[1].warning(texts)).contains("port 9000"))
    }

    func test_x_fr20_a_refused_change_is_said_with_its_reason() async {
        let subsystem = FakeSubsystem([Self.two])
        let model = await self.model(subsystem)
        subsystem.refusal = "there is no such folder"
        await model.share("/Users/me/my files", with: model.items[1], true)
        XCTAssertEqual(subsystem.asked, [["share", "zorin-18-core", "/Users/me/my files", "on"]])
        XCTAssertEqual(model.refused, "The change was not made: there is no such folder")
        XCTAssertEqual(model.refusals, 1)
        subsystem.refusal = nil
        await model.share("Documents", with: model.items[0], false)
        XCTAssertNil(model.refused)
    }

    func test_l_fr16_a_disk_is_shown_where_it_is_and_taken_away_by_its_name() async {
        let subsystem = FakeSubsystem([Self.two])
        let model = await self.model(subsystem)
        let disks = model.items[0].instance.disks ?? []
        XCTAssertEqual(disks.map(\.place), ["/media/disk4p1", "/dev/sdb"])
        await model.detach(disks[1], from: model.items[0])
        XCTAssertEqual(subsystem.asked, [["unmount", "/Users/me/a disk.img"]])
    }

    func test_l_fr17_the_app_checks_and_updates_only_when_it_is_asked() async throws {
        let subsystem = FakeSubsystem([Self.two])
        let model = await self.model(subsystem)
        let dsl = Kind.all[0]
        XCTAssertEqual(model.updates.map(\.title), ["DSL 0.1.0"])
        XCTAssertEqual(model.updates[0].text(texts), "")
        XCTAssertEqual(model.updates[0].button(texts), "Check for updates")
        XCTAssertTrue(subsystem.asked.isEmpty)

        subsystem.answer = #"{"version":"0.1.0","newer":"0.2.0"}"#
        await model.update(dsl)
        XCTAssertTrue(model.updates[0].text(texts).hasPrefix("Version 0.2.0 is available."))
        // Ubuntu runs, so the button says that it is shut down.
        XCTAssertTrue(model.updates[0].text(texts).contains("shuts down"))
        XCTAssertEqual(model.updates[0].button(texts), "Shut down and update")
        subsystem.refusal = "no approval"
        await model.update(dsl)
        XCTAssertEqual(model.updates[0].text(texts), "The update was not installed: no approval")
        XCTAssertEqual(subsystem.asked, [["update", "--check", "--json"], ["update", "--stop"]])

        // Nothing runs, and later the new version tells itself.
        var update = Update(kind: dsl)
        var report = try XCTUnwrap(Report.parse(Self.two))
        for index in report.instances.indices { report.instances[index].state = "stopped" }
        update.told(report)
        XCTAssertEqual(update.press(), ["update", "--check", "--json"])
        XCTAssertNil(update.press())
        update.done(.success(subsystem.answer))
        XCTAssertEqual(update.button(texts), "Update")
        XCTAssertEqual(update.press(), ["update"])
        // Another user's distributions run, which only the program knows.
        var others = Update(kind: dsl)
        others.told(report)
        _ = others.press()
        others.done(.success(#"{"version":"0.1.0","newer":"0.2.0","stops":true}"#))
        XCTAssertEqual(others.button(texts), "Shut down and update")
        XCTAssertEqual(others.press(), ["update", "--stop"])
        report.version = "0.2.0"
        update.told(report)
        XCTAssertEqual(update.title, "DSL 0.2.0")
        XCTAssertEqual(update.text(texts), "")
        _ = update.press()
        update.done(.success(#"{"version":"0.2.0","newer":null}"#))
        XCTAssertEqual(update.text(texts), "This is the newest version.")
    }

    func test_x_fr20_every_language_has_every_text_with_its_places() {
        let places = { (text: String) in ["{0}", "{1}"].map { text.components(separatedBy: $0).count } }
        let english = Texts.table(folder: Self.folder, language: "en")
        XCTAssertFalse(english.isEmpty)
        XCTAssertEqual(Texts.languages.count, 14)
        for language in Texts.languages {
            let own = Texts.table(folder: Self.folder, language: language)
            XCTAssertEqual(Set(own.keys), Set(english.keys), language)
            for (key, text) in own {
                XCTAssertFalse(text.isEmpty, "\(language) \(key)")
                XCTAssertEqual(places(text), places(english[key] ?? ""), "\(language) \(key)")
            }
        }
    }

    func test_x_fr20_the_users_languages_pick_the_language() {
        XCTAssertEqual(Texts.resolve(["ko-KR"]), "ko")
        XCTAssertEqual(Texts.resolve(["zh-Hant-HK"]), "zh-TW")
        XCTAssertEqual(Texts.resolve(["zh-Hans-HK"]), "zh-CN")
        XCTAssertEqual(Texts.resolve(["nl-NL", "pt-PT"]), "pt-BR")
        XCTAssertEqual(Texts.resolve(["nl"]), "en")
        XCTAssertEqual(Texts.keepWords("포트 80"), "포\u{2060}트 80")
    }

    /// The program ends with its input, and what it printed until then is told.
    func test_x_fr20_a_program_is_followed_and_its_refusal_is_told() async throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let script = folder.appendingPathComponent(Kind.all[0].program)
        try "#!/bin/sh\necho \"$@\"\necho no >&2\nexit 3\n".write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: script.path)
        let program = SubsystemProgram(folder: folder, kind: Kind.all[0], state: "/a state")
        var lines: [String] = []
        for try await line in program.follow() { lines.append(line) }
        XCTAssertEqual(lines, ["--state /a state settings --json --watch"])
        do {
            try await program.run(["port"])
            XCTFail("a program that failed is told")
        } catch {
            XCTAssertEqual(error as? Failure, Failure("no"))
        }
    }
}
